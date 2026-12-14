//! Hook type + stdin input shapes.
//!
//! `HookInput` is the permissive stdin JSON Claude Code passes to each hook
//! process. Every field is optional. Capture applies the Node defaults
//! (`session_id || "unknown"`, `cwd || cwd()`, etc.); the capsule lifecycle
//! hooks key the capsule by [`HookInput::session_key`], which has no default.
//! Field names match the snake_case keys the Node scripts read from
//! `context.*`.
//!
//! The payload is read field by field: a known field whose JSON type is not the
//! expected one is treated as absent rather than failing the whole parse, so a
//! harness payload change costs that field, not the event. Only input that is
//! not a JSON object is rejected. Keys that are not known fields are skipped
//! unread, so their values are never parsed or held in memory.
//!
//! A tool's result (`tool_result`, `tool_response`) is decoded only when
//! capture reads it, which is for Bash alone (see
//! [`tool_reads_result`]). The tool name can come after the result in the
//! object, so the result is first held as raw JSON text, scanned the way an
//! unknown key is skipped, and decoded once the whole object has been read.
//! Every other tool's result is dropped undecoded and reads as absent, so a
//! result that is valid JSON but that `serde_json::Value` cannot hold (nested
//! past the recursion limit, an out-of-range number, a lone surrogate) no
//! longer costs the event (#511). A Bash result that cannot be decoded is
//! treated like a wrong-typed field: absent, and reported.

use std::collections::BTreeMap;
use std::fmt;

use serde::de::{DeserializeOwned, IgnoredAny, MapAccess, Visitor};
use serde::{Deserialize, Deserializer};
use serde_json::value::RawValue;
use serde_json::{Map, Value};

use crate::hook::error::HookError;
use crate::hook::mapping::tool_reads_result;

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
/// defaults.
///
/// The `Deserialize` impl is lenient for every caller. Unknown keys are
/// skipped unread, whatever their value. A known key whose value has an
/// unexpected JSON type is ignored, and `null` reads as absent. A known key
/// that appears more than once takes its last value. A tool result is
/// decoded only when the tool is Bash, and one that cannot be decoded is
/// ignored. Deserializing anything other than a JSON object (or map) fails.
/// The tool-result keys are read through `serde_json`'s raw-value support, so
/// a payload carrying one must come from a `serde_json` deserializer.
#[derive(Debug, Clone, Default)]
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
    /// Deserialized only for a tool whose result capture reads (Bash); absent
    /// for every other tool.
    pub tool_result: Option<Value>,
    /// `context.tool_response` — the success-case result as Claude Code sends
    /// it in PostToolUse. Read through [`HookInput::result`], which prefers
    /// `tool_result` when both are present. Deserialized only for a tool whose
    /// result capture reads (Bash); absent for every other tool.
    pub tool_response: Option<Value>,
    /// `context.tool_use_id` — Claude Code's id for one tool call
    /// (PostToolUse, PostToolUseFailure).
    pub tool_use_id: Option<String>,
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
    /// `context.agent_id` — the subagent's unique id (SubagentStop).
    pub agent_id: Option<String>,
    /// `context.last_assistant_message` — the subagent's final response text,
    /// as Claude Code sends it in SubagentStop. Read through
    /// [`HookInput::subagent_output`], which prefers it over `output`.
    pub last_assistant_message: Option<String>,
    /// `context.output` — subagent output (SubagentStop, legacy key).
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
    /// `context.source` — how the session started (SessionStart): `startup`,
    /// `resume`, `clear`, `compact` or `fork`.
    pub source: Option<String>,
}

impl<'de> Deserialize<'de> for HookInput {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(Self::deserialize_lenient(deserializer)?.0)
    }
}

/// The payload keys `HookInput` reads. Every other key is skipped unread. The
/// tests check that each field is read through this list from its own key.
const KNOWN_KEYS: [&str; 20] = [
    "session_id",
    "cwd",
    "tool_name",
    "tool_input",
    "tool_result",
    "tool_response",
    "tool_use_id",
    "tool_error",
    "error",
    "content",
    "prompt",
    "agent_type",
    "agent_id",
    "last_assistant_message",
    "output",
    "task",
    "stop_reason",
    "reason",
    "summary",
    "source",
];

/// The known keys that hold a tool's result. Their values are held as raw
/// JSON text until the tool name is known; see the module docs.
const RESULT_KEYS: [&str; 2] = ["tool_result", "tool_response"];

/// The known keys of a payload object as read in one pass: the tool results
/// as raw JSON text, every other known key decoded.
#[derive(Default)]
struct KnownFields {
    values: Map<String, Value>,
    results: BTreeMap<String, Box<RawValue>>,
}

/// Collects the values of the known keys of a payload object (last value wins)
/// and skips every other key with [`IgnoredAny`]. A tool result is captured
/// as [`RawValue`]: serde_json finds its end with the same non-recursive scan
/// it uses to skip a value, so any valid JSON is accepted here, however deep.
struct KnownFieldsVisitor;

impl<'de> Visitor<'de> for KnownFieldsVisitor {
    type Value = KnownFields;

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a map")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut known = KnownFields::default();
        while let Some(key) = map.next_key::<String>()? {
            if RESULT_KEYS.contains(&key.as_str()) {
                known.results.insert(key, map.next_value()?);
            } else if KNOWN_KEYS.contains(&key.as_str()) {
                known.values.insert(key, map.next_value()?);
            } else {
                map.next_value::<IgnoredAny>()?;
            }
        }
        Ok(known)
    }
}

impl HookInput {
    /// Deserialize a hook payload, returning the input and the names of the
    /// known fields that were ignored because their value had an unexpected
    /// JSON type, or, for a Bash result, could not be decoded. Unknown keys
    /// are skipped unread; a missing or `null` field, or a result the tool
    /// does not read, is simply absent and is not reported.
    pub(crate) fn deserialize_lenient<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<(Self, Vec<&'static str>), D::Error> {
        let known = deserializer.deserialize_map(KnownFieldsVisitor)?;
        Ok(Self::from_known_fields(known))
    }

    /// Read the known fields of a payload one by one. See
    /// [`HookInput::deserialize_lenient`].
    fn from_known_fields(known: KnownFields) -> (Self, Vec<&'static str>) {
        let mut fields = LenientFields {
            object: known.values,
            results: known.results,
            ignored: Vec::new(),
        };
        // The tool name decides whether the result is decoded. A missing or
        // wrong-typed name maps to the `unknown` tool, which does not read it.
        let tool_name: Option<String> = fields.take("tool_name");
        let reads_result = tool_name.as_deref().is_some_and(tool_reads_result);
        // No `..Default::default()` here, on purpose: a new `HookInput`
        // field that is not read from the payload is a compile error.
        let input = Self {
            session_id: fields.take("session_id"),
            cwd: fields.take("cwd").unwrap_or_default(),
            tool_name,
            tool_input: fields.take_value("tool_input"),
            tool_result: fields.take_result("tool_result", reads_result),
            tool_response: fields.take_result("tool_response", reads_result),
            tool_use_id: fields.take("tool_use_id"),
            tool_error: fields.take("tool_error"),
            error: fields.take("error"),
            content: fields.take("content"),
            prompt: fields.take("prompt"),
            agent_type: fields.take("agent_type"),
            agent_id: fields.take("agent_id"),
            last_assistant_message: fields.take("last_assistant_message"),
            output: fields.take("output"),
            task: fields.take("task"),
            stop_reason: fields.take("stop_reason"),
            reason: fields.take("reason"),
            summary: fields.take("summary"),
            source: fields.take("source"),
        };
        (input, fields.ignored)
    }
}

/// A payload object being read one typed field at a time, recording the keys
/// whose values did not have the expected type.
struct LenientFields {
    object: Map<String, Value>,
    results: BTreeMap<String, Box<RawValue>>,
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

    /// Take `key` as arbitrary JSON, moving the value out without a
    /// round-trip. Missing or `null` → `None`; never ignored.
    fn take_value(&mut self, key: &'static str) -> Option<Value> {
        self.object.remove(key).filter(|value| !value.is_null())
    }

    /// Take the tool result held raw under `key`. When the tool does not read
    /// its result it is dropped undecoded → `None`. Otherwise it is decoded as
    /// arbitrary JSON: `null` → `None`; JSON that `Value` cannot hold (too
    /// deep, an out-of-range number, a lone surrogate) → `None`, with `key`
    /// recorded as ignored.
    fn take_result(&mut self, key: &'static str, read: bool) -> Option<Value> {
        let raw = self.results.remove(key)?;
        if !read {
            return None;
        }
        match serde_json::from_str(raw.get()) {
            Ok(Value::Null) => None,
            Ok(value) => Some(value),
            Err(_) => {
                self.ignored.push(key);
                None
            }
        }
    }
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

    /// The subagent's final output: Claude Code's `last_assistant_message`
    /// when it has text, otherwise the legacy `output` key. An empty or
    /// whitespace-only value counts as absent.
    ///
    /// These are separate fields rather than a serde alias so that a payload
    /// carrying both keys still deserializes (an alias would reject it as a
    /// duplicate field, and the hook would drop the event).
    pub fn subagent_output(&self) -> Option<&str> {
        let non_blank = |s: &&str| !s.trim().is_empty();
        self.last_assistant_message
            .as_deref()
            .filter(non_blank)
            .or_else(|| self.output.as_deref().filter(non_blank))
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

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::hook::map_capture;

    /// The fields that hold arbitrary JSON; every other field is a string.
    const VALUE_FIELDS: [&str; 3] = ["tool_input", "tool_result", "tool_response"];

    fn parse(v: Value) -> HookInput {
        serde_json::from_value(v).expect("an object payload always parses")
    }

    /// Parse the way the hook parses stdin, returning the ignored fields too.
    fn parse_reporting(v: &Value) -> (HookInput, Vec<&'static str>) {
        let text = v.to_string();
        HookInput::deserialize_lenient(&mut serde_json::Deserializer::from_str(&text))
            .expect("an object payload always parses")
    }

    /// Every `HookInput` field name, discovered from its `Debug` output so a
    /// newly added field is covered by the tests below without editing them.
    fn discovered_fields() -> Vec<String> {
        let fields: Vec<String> = format!("{:#?}", HookInput::default())
            .lines()
            .filter_map(|line| line.strip_prefix("    ")?.split_once(": "))
            .map(|(name, _)| name.to_string())
            .collect();
        assert!(
            fields.len() > VALUE_FIELDS.len(),
            "discovery found {fields:?}"
        );
        for value_field in VALUE_FIELDS {
            assert!(
                fields.iter().any(|f| f == value_field),
                "{value_field} is not a field"
            );
        }
        fields
    }

    /// The marker value `every_field_is_read_from_its_key` sets for a field.
    /// The tool name is Bash, the tool whose result is read, so the result
    /// fields are decoded too.
    fn marker(name: &str) -> String {
        match name {
            "tool_name" => "Bash".to_string(),
            _ => format!("v-{name}"),
        }
    }

    /// Every field is read from the payload under its own key: a payload that
    /// sets all of them populates all of them and ignores none. A field added
    /// to the struct but read under a mistyped key fails here.
    #[test]
    fn every_field_is_read_from_its_key() {
        let fields = discovered_fields();
        let object: Map<String, Value> = fields
            .iter()
            .map(|name| (name.clone(), Value::String(marker(name))))
            .collect();
        let (input, ignored) = parse_reporting(&Value::Object(object));
        assert!(ignored.is_empty(), "ignored: {ignored:?}");
        // Compact form: `HookInput { session_id: Some("v-session_id"), cwd: "v-cwd", … }`.
        let debug = format!("{input:?}");
        let populated: Vec<(&str, &str)> = debug
            .strip_prefix("HookInput { ")
            .and_then(|rest| rest.strip_suffix(" }"))
            .unwrap_or_else(|| panic!("unexpected Debug shape: {debug}"))
            .split(", ")
            .filter_map(|pair| pair.split_once(": "))
            .collect();
        assert_eq!(populated.len(), fields.len(), "{debug}");
        for (name, value) in populated {
            assert!(
                value.contains(&format!("\"{}\"", marker(name))),
                "{name} not populated: {value}"
            );
        }
    }

    /// A key repeated in the payload takes its last value.
    #[test]
    fn duplicate_key_takes_the_last_value() {
        let input: HookInput =
            serde_json::from_str(r#"{"prompt": "first", "cwd": "/repo", "prompt": "second"}"#)
                .expect("duplicate keys parse");
        assert_eq!(input.prompt.as_deref(), Some("second"));
    }

    /// A wrong-typed value in any known string field costs only that field:
    /// every other field still parses. Value fields accept any JSON (a result
    /// field is read for Bash, the tool whose result capture reads).
    #[test]
    fn wrong_typed_string_field_is_dropped_not_the_event() {
        let fields = discovered_fields();
        for field in fields.iter().map(String::as_str) {
            if VALUE_FIELDS.contains(&field) {
                for any in [json!(42), json!(true), json!({"k": "v"}), json!(["a"])] {
                    let (input, ignored) =
                        parse_reporting(&json!({ "tool_name": "Bash", field: any }));
                    assert!(ignored.is_empty(), "{field} = {any}");
                    assert!(
                        format!("{input:?}").contains(&format!("{field}: Some({any:?})")),
                        "{field} = {any} not kept: {input:?}"
                    );
                }
                continue;
            }
            for bad in [json!(42), json!(true), json!({"k": "v"}), json!(["a"])] {
                let mut payload = json!({
                    "session_id": "s1",
                    "cwd": "/repo",
                    "prompt": "hello",
                    "tool_name": "Read",
                    "tool_input": {"file_path": "/x.rs"},
                });
                payload[field] = bad.clone();
                assert_eq!(parse_reporting(&payload).1, [field], "{field} = {bad}");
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

    /// The fields added by #357 (`agent_id`, `last_assistant_message`) and
    /// #359 (`source`) are read leniently, named here so the check does not
    /// depend on field discovery: a wrong-typed value drops only that field.
    #[test]
    fn subagent_and_session_start_fields_are_lenient() {
        let valid = json!({
            "session_id": "s1", "cwd": "/repo", "agent_id": "a1",
            "last_assistant_message": "done", "source": "compact",
        });
        let (input, ignored) = parse_reporting(&valid);
        assert!(ignored.is_empty(), "{ignored:?}");
        assert_eq!(input.agent_id.as_deref(), Some("a1"));
        assert_eq!(input.last_assistant_message.as_deref(), Some("done"));
        assert_eq!(input.source.as_deref(), Some("compact"));

        for field in ["agent_id", "last_assistant_message", "source"] {
            let mut payload = valid.clone();
            payload[field] = json!(123);
            let (input, ignored) = parse_reporting(&payload);
            assert_eq!(ignored, [field]);
            let kept = |name: &str, value: Option<&str>| {
                assert_eq!(value.is_none(), name == field, "{field} = 123: {name}");
            };
            kept("agent_id", input.agent_id.as_deref());
            kept(
                "last_assistant_message",
                input.last_assistant_message.as_deref(),
            );
            kept("source", input.source.as_deref());
            assert_eq!(input.session_id.as_deref(), Some("s1"));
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
        assert!(obs.content.contains("/x.rs"));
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

    /// The hook's parse reports the wrong-typed fields it dropped, in field
    /// order, and does not report missing, `null` or unknown keys.
    #[test]
    fn parse_reports_only_wrong_typed_fields() {
        let (input, ignored) = parse_reporting(&json!({
            "prompt": ["a"], "cwd": null, "session_id": 1,
            "tool_input": 5, "unknown_key": {}, "content": "hi",
        }));
        assert_eq!(ignored, ["session_id", "prompt"]);
        assert_eq!(input.content.as_deref(), Some("hi"));
        assert_eq!(input.tool_input, Some(json!(5)));

        assert!(
            parse_reporting(&json!({"session_id": "s1", "cwd": "/repo"}))
                .1
                .is_empty()
        );
    }

    /// A wrong-typed `session_id` reads as absent, so it yields no capsule key;
    /// captured observations still record the `unknown` placeholder.
    #[test]
    fn wrong_typed_session_id_has_no_session_key() {
        for id in [json!(42), json!(["s1"]), json!({"id": "s1"}), json!(true)] {
            let (input, ignored) = parse_reporting(&json!({"session_id": id, "cwd": "/repo"}));
            assert_eq!(ignored, ["session_id"], "{id}");
            assert_eq!(input.session_key(), None, "{id}");
            assert_eq!(input.session_id_or_unknown(), "unknown", "{id}");
        }
    }

    /// Payloads whose valid known fields sit beside an unknown key holding a
    /// value `serde_json::Value` cannot represent: a lone surrogate, invalid
    /// UTF-8, an out-of-range number, or nesting deeper than serde_json's
    /// recursion limit. The old derive skipped unknown keys unread.
    fn unrepresentable_unknown_values() -> Vec<(&'static str, Vec<u8>)> {
        let with = |unknown: &str| {
            format!(r#"{{"session_id":"s1","zzz":{unknown},"cwd":"/repo","prompt":"hi"}}"#)
                .into_bytes()
        };
        let mut invalid_utf8 = with(r#""h~i""#);
        let at = invalid_utf8.iter().position(|&b| b == b'~').unwrap();
        invalid_utf8[at] = 0xFF;
        let deep_array = |n: usize| format!("{}{}", "[".repeat(n), "]".repeat(n));
        let deep_object = |n: usize| format!("{}null{}", "{\"a\":".repeat(n), "}".repeat(n));
        vec![
            ("lone leading surrogate", with(r#""\ud800""#)),
            ("lone trailing surrogate", with(r#""\udc00""#)),
            ("invalid UTF-8", invalid_utf8),
            ("out-of-range number", with("1e999")),
            ("array nested 127 deep", with(&deep_array(127))),
            ("array nested 100000 deep", with(&deep_array(100_000))),
            ("object nested 200 deep", with(&deep_object(200))),
        ]
    }

    /// Unknown keys are skipped without being read into memory, so a value
    /// under one never costs the event (the old derive's behaviour).
    #[test]
    fn unknown_key_with_unrepresentable_value_is_skipped() {
        for (case, payload) in unrepresentable_unknown_values() {
            let input: HookInput = serde_json::from_slice(&payload)
                .unwrap_or_else(|e| panic!("{case}: dropped the event: {e}"));
            assert_eq!(input.session_id.as_deref(), Some("s1"), "{case}");
            assert_eq!(input.cwd, "/repo", "{case}");
            assert_eq!(input.prompt.as_deref(), Some("hi"), "{case}");

            let (input, ignored) =
                HookInput::deserialize_lenient(&mut serde_json::Deserializer::from_slice(&payload))
                    .unwrap_or_else(|e| panic!("{case}: hook parse dropped the event: {e}"));
            assert!(ignored.is_empty(), "{case}: {ignored:?}");
            assert_eq!(input.prompt.as_deref(), Some("hi"), "{case}");
        }
    }

    /// Tool results that are valid JSON but that `serde_json::Value` cannot
    /// hold: nested past serde_json's recursion limit, an out-of-range number,
    /// a lone surrogate. Each is paired with a label for the failure message.
    fn undecodable_results() -> Vec<(&'static str, String)> {
        let deep_array = |n: usize| format!("{}{}", "[".repeat(n), "]".repeat(n));
        let deep_object = |n: usize| format!("{}null{}", "{\"a\":".repeat(n), "}".repeat(n));
        vec![
            ("array nested 200 deep", deep_array(200)),
            ("array nested 100000 deep", deep_array(100_000)),
            (
                "object nested 200 deep",
                format!(r#"{{"file":{}}}"#, deep_object(200)),
            ),
            ("out-of-range number", r#"{"n":1e999}"#.to_string()),
            ("lone surrogate", r#"{"content":"\ud800"}"#.to_string()),
        ]
    }

    /// A Read payload with `result_key` holding `result`, the tool name placed
    /// before or after the result key.
    fn read_payload(result_key: &str, result: &str, name_first: bool) -> String {
        let name = r#""tool_name":"Read""#;
        let rest = format!(
            r#""tool_input":{{"file_path":"/repo/x.rs"}},"{result_key}":{result},"tool_use_id":"t1""#
        );
        let body = if name_first {
            format!("{name},{rest}")
        } else {
            format!("{rest},{name}")
        };
        format!(r#"{{"session_id":"s1","cwd":"/repo",{body}}}"#)
    }

    /// #511: a tool that never reads its result is captured with its inputs
    /// when the result cannot be decoded, whichever key carries it and
    /// wherever the tool name sits in the object. The result is skipped
    /// unread, so it is absent rather than reported as ignored.
    #[test]
    fn undecodable_unused_result_keeps_the_event() {
        for (case, result) in undecodable_results() {
            for key in ["tool_result", "tool_response"] {
                for name_first in [true, false] {
                    let payload = read_payload(key, &result, name_first);
                    let label = format!("{case}, {key}, name first: {name_first}");
                    let (input, ignored) = HookInput::deserialize_lenient(
                        &mut serde_json::Deserializer::from_str(&payload),
                    )
                    .unwrap_or_else(|e| panic!("{label}: dropped the event: {e}"));
                    assert!(ignored.is_empty(), "{label}: {ignored:?}");
                    assert_eq!(input.tool_name.as_deref(), Some("Read"), "{label}");
                    assert_eq!(input.tool_use_id.as_deref(), Some("t1"), "{label}");
                    assert_eq!(input.result(), None, "{label}");

                    let obs = map_capture(HookType::PostToolUse, &input).expect("captured");
                    assert_eq!(obs.content, "Tool: Read\n\nFile: /repo/x.rs", "{label}");
                }
            }
        }
    }

    /// A non-Bash tool's result is skipped unread even when it would decode:
    /// it is never stored, so it is not held either.
    #[test]
    fn unused_result_is_not_held() {
        for tool in [
            "Read",
            "Write",
            "Edit",
            "Grep",
            "WebFetch",
            "Task",
            "mcp__x__y",
        ] {
            let input = parse(json!({
                "session_id": "s1", "cwd": "/repo", "tool_name": tool,
                "tool_result": {"content": "secret file body"},
                "tool_response": "secret file body",
            }));
            assert_eq!(input.tool_result, None, "{tool}");
            assert_eq!(input.tool_response, None, "{tool}");
        }
        // No tool name maps to the `unknown` tool, which does not read it.
        let input = parse(json!({"tool_response": {"k": "v"}}));
        assert_eq!(input.tool_response, None);
    }

    /// Bash reads its result, so a decodable one is kept as before, whichever
    /// side of the tool name it sits on.
    #[test]
    fn bash_result_is_decoded_on_either_side_of_the_tool_name() {
        for payload in [
            r#"{"tool_name":"Bash","tool_response":{"stdout":"ok","stderr":""}}"#,
            r#"{"tool_response":{"stdout":"ok","stderr":""},"tool_name":"Bash"}"#,
        ] {
            let (input, ignored) =
                HookInput::deserialize_lenient(&mut serde_json::Deserializer::from_str(payload))
                    .expect("parses");
            assert!(ignored.is_empty(), "{ignored:?}");
            assert_eq!(
                input.tool_response,
                Some(json!({"stdout": "ok", "stderr": ""}))
            );
        }
    }

    /// A Bash result that cannot be decoded costs that field, not the event:
    /// the command is still captured with no output, and the field is
    /// reported as ignored. Its text is never stored.
    #[test]
    fn undecodable_bash_result_drops_only_the_result() {
        for (case, result) in undecodable_results() {
            for key in ["tool_result", "tool_response"] {
                for name_first in [true, false] {
                    let payload = read_payload(key, &result, name_first)
                        .replace(r#""Read""#, r#""Bash""#)
                        .replace(r#""file_path":"/repo/x.rs""#, r#""command":"ls""#);
                    let label = format!("{case}, {key}, name first: {name_first}");
                    let (input, ignored) = HookInput::deserialize_lenient(
                        &mut serde_json::Deserializer::from_str(&payload),
                    )
                    .unwrap_or_else(|e| panic!("{label}: dropped the event: {e}"));
                    assert_eq!(ignored, [key], "{label}");
                    assert_eq!(input.result(), None, "{label}");
                    let obs = map_capture(HookType::PostToolUse, &input).expect("captured");
                    assert_eq!(obs.content, "Tool: Bash\n\n$ ls", "{label}");
                }
            }
        }

        // An undecodable `tool_result` falls back to a readable `tool_response`.
        let payload = format!(
            r#"{{"tool_name":"Bash","tool_result":{},"tool_response":{{"stdout":"ok"}}}}"#,
            "[".repeat(200) + &"]".repeat(200)
        );
        let (input, ignored) =
            HookInput::deserialize_lenient(&mut serde_json::Deserializer::from_str(&payload))
                .expect("parses");
        assert_eq!(ignored, ["tool_result"]);
        assert_eq!(input.result(), Some(&json!({"stdout": "ok"})));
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
