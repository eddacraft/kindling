//! Event → observation mapping.
//!
//! Byte-for-byte port of the Node adapter's capture mapping:
//! `packages/kindling-adapter-claude-code/src/claude-code/{mapping.ts,
//! provenance.ts}` (content formatting + provenance), using the adapter
//! filter port in [`crate::hook::filter`].
//!
//! Each builder returns an [`ObservationInput`] with `scopeIds`
//! `{ sessionId }`; [`in_project`] then sets `repoId` to the project root the
//! hook routes the database on and records the raw working directory as
//! `provenance.cwd` (#343). This is a deliberate departure from Node's
//! `mapping.ts`, which stored the *raw* `cwd` as `repoId`, so work captured
//! in a subdirectory never matched project-scoped recall.

use kindling_types::{ObservationInput, ObservationKind, ScopeIds};
use serde_json::{Map, Value};
use uuid::{uuid, Uuid};

use crate::hook::filter::{
    extract_command_name, filter_content, filter_tool_result, sanitize_command_assignments,
    sanitize_url, truncate_content, MAX_CONTENT_LENGTH, MAX_RESULT_LENGTH,
};
use crate::hook::input::HookInput;

/// Sanitize a free-form hook field (tool arguments, error strings, metadata):
/// redact shell variable assignments, strip sensitive URL parts, mask secrets,
/// and apply the default content length cap.
fn sanitize_field(value: &str) -> String {
    let assigned = sanitize_command_assignments(value);
    filter_content(&assigned, MAX_CONTENT_LENGTH)
}

/// Sanitize a URL field (strip userinfo, query string, and fragment; mask any
/// remaining secrets; apply the default length cap).
fn sanitize_url_field(url: &str) -> String {
    let cleaned = sanitize_url(url);
    truncate_content(&cleaned, MAX_CONTENT_LENGTH)
}

/// Map a tool name to its observation kind. Mirrors `TOOL_TO_KIND_MAP` with the
/// `?? 'tool_call'` default for unknown tools.
fn tool_to_kind(tool_name: &str) -> ObservationKind {
    match tool_name {
        "Write" | "Edit" => ObservationKind::FileDiff,
        "Bash" => ObservationKind::Command,
        // Read | Glob | Grep | Task | WebFetch | WebSearch | AskUserQuestion |
        // Skill | <unknown> → tool_call
        _ => ObservationKind::ToolCall,
    }
}

/// Whether capture reads this tool's result (`tool_result` / `tool_response`).
/// Only Bash does (see the contract on [`format_tool_content`]). The hook
/// stdin parse reports a result it cannot decode only for such a tool; for
/// any other tool the result is quietly left out, since capture would not use
/// it (#511).
pub(crate) fn tool_reads_result(tool_name: &str) -> bool {
    tool_name == "Bash"
}

/// `event.toolInput?.<key>` as a `&str`, if present and a string.
fn input_str<'a>(input: &'a Value, key: &str) -> Option<&'a str> {
    input.get(key).and_then(Value::as_str)
}

/// Build the `scopeIds` for a captured observation: `{ sessionId }`, with the
/// Node `session_id || 'unknown'` default. [`in_project`] adds `repoId`.
fn capture_scope(hook: &HookInput) -> ScopeIds {
    ScopeIds {
        session_id: Some(sanitize_field(&hook.session_id_or_unknown())),
        ..Default::default()
    }
}

/// Place a captured observation in its project (#343): `scopeIds.repoId` is
/// `project_root`, the root the hook routes the database on, and the raw
/// working directory is kept as `provenance.cwd`, the last provenance key.
/// Both are sanitized like any other hook field.
///
/// The Node adapter stored the raw cwd as `repoId`, so work captured in a
/// subdirectory never matched the project-root scope that recall used.
pub(crate) fn in_project(
    mut observation: ObservationInput,
    hook: &HookInput,
    project_root: &str,
) -> ObservationInput {
    observation.scope_ids.repo_id = Some(sanitize_field(project_root));
    observation.provenance.get_or_insert_with(Map::new).insert(
        "cwd".to_string(),
        Value::String(sanitize_field(&hook.cwd_or_process())),
    );
    observation
}

/// The UUIDv5 namespace for deterministic hook observation ids (#345).
///
/// Fixed forever, like the `claude-code:<session_id>:<tool_use_id>` key
/// format: changing either re-keys every hook id, so an event delivered by an
/// older and a newer kindling would no longer dedup.
pub(crate) const KINDLING_HOOK_NAMESPACE: Uuid = uuid!("763d83a8-fae6-4fde-b246-2454b1e374d2");

/// The harness named in a hook id's key.
const HOOK_HARNESS: &str = "claude-code";

/// The deterministic id of a tool event:
/// `UUIDv5(KINDLING_HOOK_NAMESPACE, "claude-code:<session_id>:<tool_use_id>")`,
/// from the raw payload values. `None` (a server-assigned random id) unless
/// both are present and not blank; a whitespace-only value counts as missing,
/// as it does for the session capsule. A non-blank value goes into the key
/// untrimmed.
///
/// The key joins the two ids with `:` and does not escape them. That is safe
/// because Claude Code's session ids are UUIDs and its tool-use ids are
/// `toolu_…`, neither containing `:`. A harness whose ids can contain `:` must
/// not reuse this key (for example, give it its own prefix).
///
/// The daemon keeps the first row stored under an id, so a re-delivered event
/// is stored once and a re-send cannot replace the stored row.
fn tool_event_id(hook: &HookInput) -> Option<String> {
    let session_id = hook
        .session_id
        .as_deref()
        .filter(|s| !s.trim().is_empty())?;
    let tool_use_id = hook
        .tool_use_id
        .as_deref()
        .filter(|s| !s.trim().is_empty())?;
    let key = format!("{HOOK_HARNESS}:{session_id}:{tool_use_id}");
    Some(Uuid::new_v5(&KINDLING_HOOK_NAMESPACE, key.as_bytes()).to_string())
}

/// Map a PostToolUse / PostToolUseFailure event to an observation. Ports
/// `mapToolUseEvent` + `formatToolContent` + `extractToolUseProvenance`. The
/// id is [`tool_event_id`]'s, so a re-delivered event is stored once.
pub fn map_tool_use(hook: &HookInput) -> ObservationInput {
    let tool_name = hook.tool_name.as_deref().unwrap_or("unknown");
    let kind = tool_to_kind(tool_name);
    let content = format_tool_content(hook, tool_name);
    let provenance = extract_tool_use_provenance(hook, tool_name);

    ObservationInput {
        id: tool_event_id(hook),
        kind,
        content,
        provenance: Some(provenance),
        ts: None,
        scope_ids: capture_scope(hook),
        redacted: None,
    }
}

/// Map a UserPromptSubmit event to a `message` observation. Ports
/// `mapUserPromptEvent` + `extractUserPromptProvenance`.
pub fn map_user_prompt(hook: &HookInput, user_content: &str) -> ObservationInput {
    let content = filter_content(user_content, 10_000);
    let mut provenance = Map::new();
    provenance.insert("role".to_string(), Value::String("user".to_string()));
    provenance.insert(
        "length".to_string(),
        Value::from(utf16_len(user_content) as u64),
    );

    ObservationInput {
        id: None,
        kind: ObservationKind::Message,
        content,
        provenance: Some(provenance),
        ts: None,
        scope_ids: capture_scope(hook),
        redacted: None,
    }
}

/// Map a SubagentStop event to a `node_end` observation. Ports
/// `mapSubagentStopEvent` + `formatSubagentContent` +
/// `extractSubagentProvenance`, reading the subagent's final text through
/// [`HookInput::subagent_output`] and recording Claude Code's `agent_id`.
pub fn map_subagent_stop(hook: &HookInput) -> ObservationInput {
    let agent_type = hook.agent_type.as_deref().map(sanitize_field);
    let agent_output = hook.subagent_output();

    // formatSubagentContent: `Subagent: <type||'unknown'>` then, if output,
    // `Output:\n<filtered(5000)>`, joined by "\n\n".
    let mut parts: Vec<String> = vec![format!(
        "Subagent: {}",
        agent_type.as_deref().unwrap_or("unknown")
    )];
    if let Some(output) = agent_output {
        let filtered = filter_content(output, 5_000);
        parts.push(format!("Output:\n{filtered}"));
    }
    let content = parts.join("\n\n");

    // extractSubagentProvenance. Absent `agentType`/`agentId` keys are
    // omitted, never serialized as null.
    let mut provenance = Map::new();
    if let Some(agent_type) = agent_type {
        provenance.insert("agentType".to_string(), Value::String(agent_type));
    }
    if let Some(agent_id) = hook.agent_id.as_deref() {
        provenance.insert(
            "agentId".to_string(),
            Value::String(sanitize_field(agent_id)),
        );
    }
    provenance.insert("hasOutput".to_string(), Value::Bool(agent_output.is_some()));
    provenance.insert(
        "outputLength".to_string(),
        Value::from(agent_output.map(utf16_len).unwrap_or(0) as u64),
    );

    ObservationInput {
        id: None,
        kind: ObservationKind::NodeEnd,
        content,
        provenance: Some(provenance),
        ts: None,
        scope_ids: capture_scope(hook),
        redacted: None,
    }
}

/// Port of `formatToolContent`. Parts joined by `"\n\n"`, first `Tool: <name>`.
/// All captured tool arguments and error text are run through hook filtering so
/// sensitive values (secrets, shell variable assignments, URL credentials/query
/// strings) are sanitized before observation creation.
///
/// # Tool-result capture contract
///
/// - **Bash** is the only tool whose result is captured, secret-masked and
///   capped at [`MAX_RESULT_LENGTH`] by [`filter_tool_result`]. For Claude
///   Code's `{stdout, stderr}` response that is the stdout/stderr text (see
///   [`bash_output_text`]). Any other shape is stored as the result itself: a
///   string as-is, other JSON pretty-printed.
/// - **Every other tool** (Read, Write, Edit, Glob, Grep, Task, WebFetch,
///   WebSearch and unknown tools) records its sanitized inputs only (file
///   path, pattern, URL, query, subagent type and description, or input keys)
///   and its result is never read. File contents, fetched pages and search
///   output are large and likely to carry secrets.
/// - **Error text** (`tool_error`) is captured, sanitized, for every tool.
/// - Provenance reads one value from a result: Bash's exit code
///   ([`extract_exit_code`]).
///
/// This covers PostToolUse results only. A subagent's final output is stored
/// separately by [`map_subagent_stop`].
///
/// There is no setting to change this. The retired Node adapter's
/// `captureResults` switch was not carried over. The contract is pinned by the
/// tool-result capture tests below.
fn format_tool_content(hook: &HookInput, tool_name: &str) -> String {
    let empty = Value::Object(Map::new());
    let input = hook.tool_input.as_ref().unwrap_or(&empty);
    let clean_tool = sanitize_field(tool_name);
    let mut parts: Vec<String> = vec![format!("Tool: {clean_tool}")];

    match tool_name {
        "Read" => {
            if let Some(fp) = input_str(input, "file_path") {
                parts.push(format!("File: {}", sanitize_field(fp)));
            }
        }
        "Write" => {
            if let Some(fp) = input_str(input, "file_path") {
                parts.push(format!("File: {}", sanitize_field(fp)));
            }
            parts.push("Action: Created/overwrote file".to_string());
        }
        "Edit" => {
            if let Some(fp) = input_str(input, "file_path") {
                parts.push(format!("File: {}", sanitize_field(fp)));
            }
            parts.push("Action: Edited file".to_string());
        }
        "Bash" => {
            if let Some(cmd) = input_str(input, "command") {
                parts.push(format!("$ {}", sanitize_field(cmd)));
            }
            let bash_text = bash_output_text(hook.result());
            let result = bash_text.as_ref().or(hook.result());
            if let Some(result_str) = filter_tool_result(tool_name, result, MAX_RESULT_LENGTH) {
                // JS pushes only truthy strings; an empty string is falsy and
                // is skipped.
                if !result_str.is_empty() {
                    parts.push(result_str);
                }
            }
        }
        "Glob" | "Grep" => {
            if let Some(p) = input_str(input, "pattern") {
                parts.push(format!("Pattern: {}", sanitize_field(p)));
            }
            if let Some(p) = input_str(input, "path") {
                parts.push(format!("Path: {}", sanitize_field(p)));
            }
        }
        "Task" => {
            if let Some(a) = input_str(input, "subagent_type") {
                parts.push(format!("Agent: {}", sanitize_field(a)));
            }
            if let Some(d) = input_str(input, "description") {
                parts.push(format!("Task: {}", sanitize_field(d)));
            }
        }
        "WebFetch" => {
            if let Some(u) = input_str(input, "url") {
                parts.push(format!("URL: {}", sanitize_url_field(u)));
            }
        }
        "WebSearch" => {
            if let Some(q) = input_str(input, "query") {
                parts.push(format!("Query: {}", sanitize_field(q)));
            }
        }
        _ => {
            // Unknown tool: show input keys (insertion order) when toolInput is
            // an object. `Object.keys({}).join(', ')` === "" → still pushed,
            // matching `if (event.toolInput)` (truthy even when empty).
            if let Some(obj) = input.as_object() {
                let keys: Vec<String> = obj.keys().map(|k| sanitize_field(k)).collect();
                parts.push(format!("Input keys: {}", keys.join(", ")));
            }
        }
    }

    if let Some(err) = hook.tool_error.as_deref() {
        parts.push(format!("Error: {}", sanitize_field(err)));
    }

    parts.join("\n\n")
}

/// Port of `extractToolUseProvenance`. Returns an object that OMITS keys whose
/// JS value would be `undefined` (never serializes them as null), and sanitizes
/// or omits sensitive values across all provenance fields.
fn extract_tool_use_provenance(hook: &HookInput, tool_name: &str) -> Map<String, Value> {
    let empty = Value::Object(Map::new());
    let input = hook.tool_input.as_ref().unwrap_or(&empty);
    let mut p = Map::new();

    p.insert(
        "toolName".to_string(),
        Value::String(sanitize_field(tool_name)),
    );
    p.insert(
        "hasError".to_string(),
        Value::Bool(hook.tool_error.is_some()),
    );

    // Helper: set a sanitized string key only when present (else omit, like a
    // JS `undefined` value dropped by JSON.stringify).
    let set_opt_str = |p: &mut Map<String, Value>, key: &str, jskey: &str| {
        if let Some(v) = input_str(input, key) {
            p.insert(jskey.to_string(), Value::String(sanitize_field(v)));
        }
    };

    match tool_name {
        "Read" | "Write" => {
            set_opt_str(&mut p, "file_path", "filePath");
        }
        "Edit" => {
            set_opt_str(&mut p, "file_path", "filePath");
            p.insert(
                "hasOldString".to_string(),
                Value::Bool(input.get("old_string").map(is_truthy).unwrap_or(false)),
            );
        }
        "Bash" => {
            // command = executable name after skipping leading variable
            // assignments and command separators; omitted when absent or when
            // only variable assignments / secrets are present.
            if let Some(name) = command_name(input_str(input, "command")) {
                p.insert("command".to_string(), Value::String(name));
            }
            // exitCode = number from result .exitCode / .exit_code if present.
            if let Some(code) = extract_exit_code(hook.result()) {
                p.insert("exitCode".to_string(), Value::from(code));
            }
        }
        "Glob" | "Grep" => {
            set_opt_str(&mut p, "pattern", "pattern");
            set_opt_str(&mut p, "path", "path");
        }
        "Task" => {
            set_opt_str(&mut p, "subagent_type", "subagentType");
            set_opt_str(&mut p, "description", "description");
        }
        "WebFetch" => {
            if let Some(u) = input_str(input, "url") {
                let sanitized = sanitize_url_field(u);
                if !sanitized.is_empty() {
                    p.insert("url".to_string(), Value::String(sanitized));
                }
            }
        }
        "WebSearch" => {
            set_opt_str(&mut p, "query", "query");
        }
        _ => {
            // Unknown tool: inputKeys = array of input keys (insertion order),
            // only when toolInput is present (truthy). `Object.keys`.
            if let Some(obj) = input.as_object() {
                let keys: Vec<Value> = obj
                    .keys()
                    .map(|k| Value::String(sanitize_field(k)))
                    .collect();
                p.insert("inputKeys".to_string(), Value::Array(keys));
            }
        }
    }

    p
}

/// JS truthiness for `!!event.toolInput?.old_string` and similar: any non-empty
/// string, non-zero number, `true`, non-null object/array is truthy. We only
/// need the cases that appear for `old_string` (a string), but keep this
/// general for safety.
fn is_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().map(|f| f != 0.0).unwrap_or(true),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// `extractCommandName`: extract the executable name while skipping leading
/// shell variable assignments (`VAR=value`) and operators; `None` when absent
/// or when only assignments/secrets are present.
fn command_name(command: Option<&str>) -> Option<String> {
    extract_command_name(command)
}

/// `extractExitCode`: an integer `exitCode` or `exit_code` from an object
/// result. JS checks `typeof === 'number'`; we accept any JSON number and
/// return it as `i64` (exit codes are integers).
fn extract_exit_code(result: Option<&Value>) -> Option<i64> {
    let obj = result?.as_object()?;
    for key in ["exitCode", "exit_code"] {
        if let Some(n) = obj.get(key).and_then(Value::as_i64) {
            return Some(n);
        }
    }
    None
}

/// UTF-16 code-unit length of a string, matching JS `String.prototype.length`.
fn utf16_len(s: &str) -> usize {
    s.chars().map(char::len_utf16).sum()
}

/// Claude Code's Bash `tool_response` is an object carrying `stdout` and
/// `stderr`. Capture its text (stdout, then stderr when non-empty) instead of
/// a JSON dump of the object. Any other shape is left for
/// [`filter_tool_result`] to render as before.
fn bash_output_text(result: Option<&Value>) -> Option<Value> {
    let obj = result?.as_object()?;
    let stdout = obj.get("stdout")?.as_str()?;
    let stderr = obj.get("stderr").and_then(Value::as_str).unwrap_or("");
    let text = match (stdout.trim_end().is_empty(), stderr.trim_end().is_empty()) {
        (_, true) => stdout.trim_end().to_string(),
        (true, false) => stderr.trim_end().to_string(),
        (false, false) => format!("{}\n{}", stdout.trim_end(), stderr.trim_end()),
    };
    Some(Value::String(text))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn hook_with(
        tool: &str,
        input: Value,
        result: Option<Value>,
        error: Option<&str>,
    ) -> HookInput {
        HookInput {
            session_id: Some("s1".to_string()),
            cwd: "/repo".to_string(),
            tool_name: Some(tool.to_string()),
            tool_input: Some(input),
            tool_result: result,
            tool_error: error.map(String::from),
            ..HookInput::default()
        }
    }

    fn bash_with_response(response: Value) -> HookInput {
        HookInput {
            tool_response: Some(response),
            ..hook_with("Bash", json!({ "command": "make" }), None, None)
        }
    }

    #[test]
    fn bash_tool_response_stdout_is_captured_as_text() {
        let hook = bash_with_response(json!({ "stdout": "built\n", "stderr": "" }));
        assert_eq!(map_tool_use(&hook).content, "Tool: Bash\n\n$ make\n\nbuilt");
    }

    #[test]
    fn bash_tool_response_stderr_follows_stdout() {
        let hook = bash_with_response(json!({ "stdout": "built", "stderr": "warning: x\n" }));
        assert_eq!(
            map_tool_use(&hook).content,
            "Tool: Bash\n\n$ make\n\nbuilt\nwarning: x"
        );
    }

    #[test]
    fn bash_tool_response_stderr_only_is_captured() {
        let hook = bash_with_response(json!({ "stdout": "", "stderr": "fatal: y" }));
        assert_eq!(
            map_tool_use(&hook).content,
            "Tool: Bash\n\n$ make\n\nfatal: y"
        );
    }

    #[test]
    fn tool_result_wins_over_tool_response() {
        let hook = HookInput {
            tool_response: Some(json!({ "stdout": "from response" })),
            ..hook_with(
                "Bash",
                json!({ "command": "make" }),
                Some(json!("from result")),
                None,
            )
        };
        assert_eq!(
            map_tool_use(&hook).content,
            "Tool: Bash\n\n$ make\n\nfrom result"
        );
    }

    #[test]
    fn read_content_and_provenance() {
        let hook = hook_with("Read", json!({ "file_path": "/a.rs" }), None, None);
        let obs = map_tool_use(&hook);
        assert_eq!(obs.kind, ObservationKind::ToolCall);
        assert_eq!(obs.content, "Tool: Read\n\nFile: /a.rs");
        let p = obs.provenance.unwrap();
        assert_eq!(p["toolName"], json!("Read"));
        assert_eq!(p["hasError"], json!(false));
        assert_eq!(p["filePath"], json!("/a.rs"));
    }

    #[test]
    fn bash_with_exit_code() {
        let hook = hook_with(
            "Bash",
            json!({ "command": "cargo build --workspace" }),
            Some(json!({ "exitCode": 0 })),
            None,
        );
        let obs = map_tool_use(&hook);
        assert_eq!(obs.kind, ObservationKind::Command);
        let p = obs.provenance.unwrap();
        assert_eq!(p["command"], json!("cargo"));
        assert_eq!(p["exitCode"], json!(0));
    }

    #[test]
    fn unknown_tool_input_keys() {
        let hook = hook_with("Frobnicate", json!({ "alpha": 1, "beta": 2 }), None, None);
        let obs = map_tool_use(&hook);
        assert_eq!(obs.content, "Tool: Frobnicate\n\nInput keys: alpha, beta");
        let p = obs.provenance.unwrap();
        assert_eq!(p["inputKeys"], json!(["alpha", "beta"]));
    }

    #[test]
    fn error_appended_to_content_and_provenance() {
        let hook = hook_with("Read", json!({ "file_path": "/a" }), None, Some("boom"));
        let obs = map_tool_use(&hook);
        assert!(obs.content.ends_with("Error: boom"));
        assert_eq!(obs.provenance.unwrap()["hasError"], json!(true));
    }

    #[test]
    fn bash_command_with_assignments_sanitizes_content_and_extracts_executable() {
        let hook = hook_with(
            "Bash",
            json!({
                "command": "API_KEY=abcdef123456789 CUSTOM_VAR=supersecretvalue cargo test --workspace"
            }),
            Some(json!({ "exitCode": 0 })),
            None,
        );
        let obs = map_tool_use(&hook);
        assert!(!obs.content.contains("abcdef123456789"));
        assert!(!obs.content.contains("supersecretvalue"));
        assert!(obs
            .content
            .contains("$ API_KEY=[REDACTED] CUSTOM_VAR=[REDACTED] cargo test --workspace"));
        let p = obs.provenance.unwrap();
        assert_eq!(p["command"], json!("cargo"));
    }

    #[test]
    fn bash_assignment_only_command_omits_command_provenance() {
        let hook = hook_with(
            "Bash",
            json!({
                "command": "API_KEY=abcdef123456789 CUSTOM_VAR=supersecretvalue"
            }),
            Some(json!({ "exitCode": 0 })),
            None,
        );
        let obs = map_tool_use(&hook);
        assert!(!obs.content.contains("abcdef123456789"));
        assert!(!obs.content.contains("supersecretvalue"));
        let p = obs.provenance.unwrap();
        assert!(p.get("command").is_none());
    }

    #[test]
    fn bash_env_option_operand_is_not_recorded_as_the_executable() {
        // #541: the operand of `env -u NAME` was recorded as the executable.
        let hook = hook_with(
            "Bash",
            json!({ "command": "env -u RUST_LOG -C /repo cargo test" }),
            Some(json!({ "exitCode": 0 })),
            None,
        );
        let p = map_tool_use(&hook).provenance.unwrap();
        assert_eq!(p["command"], json!("cargo"));

        // `-S` hides the command inside a string: no executable is recorded.
        let hook = hook_with(
            "Bash",
            json!({ "command": "env -S 'cargo test'" }),
            Some(json!({ "exitCode": 0 })),
            None,
        );
        let p = map_tool_use(&hook).provenance.unwrap();
        assert!(p.get("command").is_none());
    }

    #[test]
    fn webfetch_url_sanitizes_credentials_query_and_fragment_in_content_and_provenance() {
        let hook = hook_with(
            "WebFetch",
            json!({
                "url": "https://user:supersecretpass@example.com/api/v1/resource?api_key=abcdef123456789&code=secretcode#frag"
            }),
            Some(json!("fetched ok")),
            None,
        );
        let obs = map_tool_use(&hook);
        assert!(!obs.content.contains("supersecretpass"));
        assert!(!obs.content.contains("abcdef123456789"));
        assert!(!obs.content.contains("secretcode"));
        assert!(obs
            .content
            .contains("URL: https://example.com/api/v1/resource"));
        let p = obs.provenance.unwrap();
        assert_eq!(p["url"], json!("https://example.com/api/v1/resource"));
    }

    #[test]
    fn websearch_grep_task_and_error_fields_sanitize_secrets_and_urls() {
        let search_hook = hook_with(
            "WebSearch",
            json!({
                "query": "token=abcdef123456789 https://user:pass@example.com/search?q=secret"
            }),
            None,
            Some("failed auth with Bearer abcdefghijklmnopqrstuvwxyz at https://admin:pw@example.com/cb?token=xyz"),
        );
        let search_obs = map_tool_use(&search_hook);
        assert!(!search_obs.content.contains("abcdef123456789"));
        assert!(!search_obs.content.contains("abcdefghijklmnopqrstuvwxyz"));
        assert!(!search_obs.content.contains("user:pass"));
        assert!(!search_obs.content.contains("admin:pw"));
        assert!(!search_obs.content.contains("q=secret"));
        assert!(!search_obs.content.contains("token=xyz"));
        let search_prov = search_obs.provenance.unwrap();
        let query_prov = search_prov["query"].as_str().unwrap();
        assert!(!query_prov.contains("abcdef123456789"));
        assert!(!query_prov.contains("user:pass"));
        assert!(!query_prov.contains("q=secret"));

        let grep_hook = hook_with(
            "Grep",
            json!({
                "pattern": "ghp_ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789",
                "path": "/repo/https://user:pass@example.com/p?secret=1"
            }),
            None,
            None,
        );
        let grep_obs = map_tool_use(&grep_hook);
        assert!(!grep_obs
            .content
            .contains("ghp_ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789"));
        let grep_prov = grep_obs.provenance.unwrap();
        assert_eq!(grep_prov["pattern"], json!("[REDACTED]"));

        let task_hook = hook_with(
            "Task",
            json!({
                "subagent_type": "researcher",
                "description": "check api_key=abcdef123456789 on https://example.com/path?token=secret12345"
            }),
            None,
            None,
        );
        let task_obs = map_tool_use(&task_hook);
        assert!(!task_obs.content.contains("abcdef123456789"));
        assert!(!task_obs.content.contains("token=secret12345"));
    }

    // --- Tool-result capture contract (GH-217) -----------------------------
    //
    // Only Bash results are captured. Every other tool records its sanitized
    // inputs and provenance, never its result. Error text is captured for every
    // tool. See `format_tool_content`.

    const RESULT_SENTINEL: &str = "RESULT-SENTINEL-do-not-store";

    /// Input fixtures for every non-Bash tool the mapping knows, plus one it
    /// does not.
    fn non_bash_tools() -> Vec<(&'static str, Value)> {
        vec![
            ("Read", json!({ "file_path": "/repo/a.rs" })),
            (
                "Write",
                json!({ "file_path": "/repo/a.rs", "content": "x" }),
            ),
            (
                "Edit",
                json!({ "file_path": "/repo/a.rs", "old_string": "a", "new_string": "b" }),
            ),
            ("Glob", json!({ "pattern": "**/*.rs" })),
            ("Grep", json!({ "pattern": "fn main", "path": "/repo" })),
            (
                "Task",
                json!({ "subagent_type": "researcher", "description": "look" }),
            ),
            ("WebFetch", json!({ "url": "https://example.com/page" })),
            ("WebSearch", json!({ "query": "kindling" })),
            ("SomeFutureTool", json!({ "arg": "v" })),
        ]
    }

    /// The stdin parse reports an undecodable result only for a tool this says
    /// reads it, so it must agree with the capture contract: Bash and no other
    /// tool.
    #[test]
    fn only_bash_reads_its_result() {
        assert!(tool_reads_result("Bash"));
        for (tool, _) in non_bash_tools() {
            assert!(!tool_reads_result(tool), "{tool}");
        }
        assert!(!tool_reads_result("unknown"));
    }

    #[test]
    fn non_bash_tools_never_capture_their_result() {
        for (tool, input) in non_bash_tools() {
            for result in [
                json!(RESULT_SENTINEL),
                json!({ "stdout": RESULT_SENTINEL, "content": RESULT_SENTINEL }),
            ] {
                // Claude Code sends `tool_response`; `tool_result` is the
                // legacy key. Check both.
                let legacy = hook_with(tool, input.clone(), Some(result.clone()), None);
                let current = HookInput {
                    tool_response: Some(result),
                    ..hook_with(tool, input.clone(), None, None)
                };
                for obs in [map_tool_use(&legacy), map_tool_use(&current)] {
                    assert!(
                        !obs.content.contains(RESULT_SENTINEL),
                        "{tool} content captured its result: {:?}",
                        obs.content
                    );
                    let prov = serde_json::to_string(&obs.provenance).unwrap();
                    assert!(
                        !prov.contains(RESULT_SENTINEL),
                        "{tool} provenance captured its result: {prov}"
                    );
                }
            }
        }
    }

    #[test]
    fn non_bash_tools_ignore_result_exit_code() {
        for (tool, input) in non_bash_tools() {
            let obs = map_tool_use(&hook_with(
                tool,
                input,
                Some(json!({ "exitCode": 3 })),
                None,
            ));
            let prov = obs.provenance.unwrap();
            assert!(
                !prov.contains_key("exitCode"),
                "{tool} provenance read exitCode from its result"
            );
        }
    }

    #[test]
    fn bash_result_is_captured_masked_and_capped() {
        let secret = "ghp_ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
        let output = format!(
            "{RESULT_SENTINEL} {secret}\n{}",
            "x".repeat(MAX_RESULT_LENGTH)
        );
        let obs = map_tool_use(&hook_with(
            "Bash",
            json!({ "command": "make" }),
            Some(json!({ "stdout": output, "stderr": "", "exitCode": 2 })),
            None,
        ));
        assert!(obs.content.contains(RESULT_SENTINEL));
        assert!(!obs.content.contains(secret), "secret in Bash result kept");
        assert!(
            obs.content.contains("[Truncated "),
            "Bash result not capped"
        );
        assert_eq!(obs.provenance.unwrap()["exitCode"], json!(2));
    }

    #[test]
    fn error_text_is_captured_and_masked_for_every_tool() {
        let mut tools = non_bash_tools();
        tools.push(("Bash", json!({ "command": "make" })));
        for (tool, input) in tools {
            let obs = map_tool_use(&hook_with(
                tool,
                input,
                None,
                Some("failed with api_key=abcdef123456789"),
            ));
            assert!(
                obs.content.contains("\n\nError: failed with "),
                "{tool} dropped its error text: {:?}",
                obs.content
            );
            assert!(
                !obs.content.contains("abcdef123456789"),
                "{tool} error text kept a secret"
            );
            assert_eq!(obs.provenance.unwrap()["hasError"], json!(true));
        }
    }

    /// A SubagentStop payload in Claude Code's documented shape.
    fn subagent_stop(message: &str) -> HookInput {
        serde_json::from_value(json!({
            "session_id": "s1",
            "cwd": "/repo",
            "hook_event_name": "SubagentStop",
            "stop_hook_active": false,
            "agent_id": "a1b2c3",
            "agent_type": "Explore",
            "agent_transcript_path": "/tmp/agent-a1b2c3.jsonl",
            "last_assistant_message": message,
        }))
        .expect("documented SubagentStop payload deserializes")
    }

    #[test]
    fn subagent_last_assistant_message_is_captured_with_agent_id() {
        let obs = map_subagent_stop(&subagent_stop("Found the bug in parser.rs"));
        assert_eq!(obs.kind, ObservationKind::NodeEnd);
        assert_eq!(
            obs.content,
            "Subagent: Explore\n\nOutput:\nFound the bug in parser.rs"
        );
        assert_eq!(
            Value::Object(obs.provenance.unwrap()),
            json!({
                "agentType": "Explore",
                "agentId": "a1b2c3",
                "hasOutput": true,
                "outputLength": 26
            })
        );
    }

    #[test]
    fn subagent_last_assistant_message_wins_over_legacy_output() {
        let hook = HookInput {
            output: Some("legacy text".to_string()),
            ..subagent_stop("current text")
        };
        let obs = map_subagent_stop(&hook);
        assert!(
            obs.content.ends_with("Output:\ncurrent text"),
            "{}",
            obs.content
        );
        assert!(!obs.content.contains("legacy text"));
        assert_eq!(obs.provenance.unwrap()["outputLength"], json!(12));
    }

    #[test]
    fn subagent_payload_with_both_keys_still_deserializes() {
        let hook: HookInput = serde_json::from_value(json!({
            "agent_type": "Explore",
            "output": "legacy text",
            "last_assistant_message": "current text",
        }))
        .expect("both keys deserialize");
        assert_eq!(hook.subagent_output(), Some("current text"));
    }

    #[test]
    fn subagent_empty_last_assistant_message_falls_back_to_output() {
        let hook = HookInput {
            output: Some("legacy text".to_string()),
            ..subagent_stop("  \n")
        };
        let obs = map_subagent_stop(&hook);
        assert_eq!(obs.content, "Subagent: Explore\n\nOutput:\nlegacy text");
        assert_eq!(obs.provenance.unwrap()["outputLength"], json!(11));
    }

    #[test]
    fn subagent_empty_messages_record_no_output() {
        let hook = HookInput {
            output: Some(" ".to_string()),
            ..subagent_stop("")
        };
        let obs = map_subagent_stop(&hook);
        assert_eq!(obs.content, "Subagent: Explore");
        let provenance = obs.provenance.unwrap();
        assert_eq!(provenance["hasOutput"], json!(false));
        assert_eq!(provenance["outputLength"], json!(0));
    }

    #[test]
    fn subagent_last_assistant_message_is_masked_and_capped() {
        let message = format!("Saw api_key=abcdef123456789\n{}", "x".repeat(6_000));
        let obs = map_subagent_stop(&subagent_stop(&message));
        assert!(
            !obs.content.contains("abcdef123456789"),
            "secret kept in subagent output"
        );
        assert!(
            obs.content.contains("[Truncated "),
            "subagent output not capped"
        );
        // Provenance reports the original length, as it does for `output`.
        assert_eq!(
            obs.provenance.unwrap()["outputLength"],
            json!(utf16_len(&message) as u64)
        );
    }

    #[test]
    fn subagent_agent_id_is_sanitized() {
        let hook = HookInput {
            agent_id: Some("api_key=abcdef123456789".to_string()),
            ..subagent_stop("done")
        };
        let obs = map_subagent_stop(&hook);
        let agent_id = obs.provenance.unwrap()["agentId"].clone();
        assert!(
            !agent_id.as_str().unwrap().contains("abcdef123456789"),
            "agentId kept a secret: {agent_id}"
        );
    }

    #[test]
    fn subagent_without_type_keeps_agent_id_and_message() {
        let hook = HookInput {
            agent_type: None,
            ..subagent_stop("done")
        };
        let obs = map_subagent_stop(&hook);
        assert_eq!(obs.content, "Subagent: unknown\n\nOutput:\ndone");
        assert_eq!(
            Value::Object(obs.provenance.unwrap()),
            json!({ "agentId": "a1b2c3", "hasOutput": true, "outputLength": 4 })
        );
    }

    /// A Bash tool event in session `session_id` with Claude Code's
    /// `tool_use_id`.
    fn tool_event(session_id: Option<&str>, tool_use_id: Option<&str>) -> HookInput {
        HookInput {
            session_id: session_id.map(String::from),
            tool_use_id: tool_use_id.map(String::from),
            ..hook_with("Bash", json!({ "command": "make" }), None, None)
        }
    }

    fn tool_id(session_id: Option<&str>, tool_use_id: Option<&str>) -> Option<String> {
        map_tool_use(&tool_event(session_id, tool_use_id)).id
    }

    /// #345 golden vectors: UUIDv5 under `KINDLING_HOOK_NAMESPACE` over
    /// `claude-code:<session_id>:<tool_use_id>`, as computed by Python's
    /// `uuid.uuid5`.
    #[test]
    fn tool_event_id_matches_golden_vectors() {
        assert_eq!(
            tool_id(Some("s1"), Some("toolu_01")).as_deref(),
            Some("9058e31e-e2c9-5749-8ecc-f8d33cd4b31d")
        );
        assert_eq!(
            tool_id(Some("s2"), Some("toolu_01")).as_deref(),
            Some("13d0b892-40fe-561b-81ba-7a1ff0b59e11")
        );
        assert_eq!(
            tool_id(Some("s1"), Some("toolu_02")).as_deref(),
            Some("9edbfb99-977e-56d9-a8da-f91d7269992f")
        );
    }

    /// The id is a version-5 UUID that does not carry the raw session id.
    #[test]
    fn tool_event_id_is_v5_and_hides_the_session() {
        let id = tool_id(Some("session-secret"), Some("toolu_01")).unwrap();
        let parsed = Uuid::parse_str(&id).unwrap();
        assert_eq!(parsed.get_version_num(), 5);
        assert!(!id.contains("session-secret"));
    }

    /// Without both a non-blank `session_id` and `tool_use_id`, the server
    /// assigns a random id. Whitespace-only counts as missing, as it does for
    /// the session capsule (`HookInput::session_key`).
    #[test]
    fn tool_event_without_both_ids_gets_no_id() {
        for (session, tool_use) in [
            (Some("s1"), None),
            (Some("s1"), Some("")),
            (None, Some("toolu_01")),
            (Some(""), Some("toolu_01")),
            (Some("  "), Some("toolu_01")),
            (Some("s1"), Some(" \t")),
            (None, None),
        ] {
            assert_eq!(tool_id(session, tool_use), None, "{session:?} {tool_use:?}");
        }
    }

    /// PostToolUseFailure gets the same id as PostToolUse for the same pair.
    #[test]
    fn failure_event_gets_the_same_id() {
        let hook = HookInput {
            error: Some("exit 1".to_string()),
            ..tool_event(Some("s1"), Some("toolu_01"))
        };
        let success = crate::hook::map_capture(crate::hook::HookType::PostToolUse, &hook);
        let failure = crate::hook::map_capture(crate::hook::HookType::PostToolUseFailure, &hook);
        assert_eq!(
            failure.unwrap().id.as_deref(),
            Some("9058e31e-e2c9-5749-8ecc-f8d33cd4b31d")
        );
        assert_eq!(
            success.unwrap().id.as_deref(),
            Some("9058e31e-e2c9-5749-8ecc-f8d33cd4b31d")
        );
    }

    /// User prompts and subagent stops keep server-assigned ids even when the
    /// payload carries a `tool_use_id`.
    #[test]
    fn prompt_and_subagent_events_get_no_id() {
        let hook = HookInput {
            prompt: Some("hello".to_string()),
            agent_type: Some("Explore".to_string()),
            ..tool_event(Some("s1"), Some("toolu_01"))
        };
        assert_eq!(map_user_prompt(&hook, "hello").id, None);
        assert_eq!(map_subagent_stop(&hook).id, None);
        let prompt = crate::hook::map_capture(crate::hook::HookType::UserPromptSubmit, &hook);
        assert_eq!(prompt.unwrap().id, None);
        let stop = crate::hook::map_capture(crate::hook::HookType::SubagentStop, &hook);
        assert_eq!(stop.unwrap().id, None);
    }

    /// Every capture builder, placed in its project, stores the project root
    /// as `repoId` and the raw working directory as the last provenance key.
    #[test]
    fn in_project_sets_the_root_as_repo_id_and_keeps_the_cwd() {
        let hook = HookInput {
            cwd: "/work/repo/crates/sub".to_string(),
            agent_type: Some("Explore".to_string()),
            ..hook_with("Read", json!({ "file_path": "/a.rs" }), None, None)
        };
        for observation in [
            map_tool_use(&hook),
            map_user_prompt(&hook, "hello"),
            map_subagent_stop(&hook),
        ] {
            assert_eq!(observation.scope_ids.repo_id, None);
            let placed = in_project(observation, &hook, "/work/repo");
            assert_eq!(placed.scope_ids.repo_id.as_deref(), Some("/work/repo"));
            assert_eq!(placed.scope_ids.session_id.as_deref(), Some("s1"));
            let provenance = placed.provenance.unwrap();
            assert_eq!(provenance["cwd"], json!("/work/repo/crates/sub"));
            assert_eq!(
                provenance.keys().next_back().map(String::as_str),
                Some("cwd")
            );
        }
    }

    /// The root and the cwd are sanitized like any other hook field.
    #[test]
    fn in_project_masks_secrets_in_the_root_and_the_cwd() {
        // Assembled at runtime so the source holds no credential-shaped literal.
        let secret = format!("{}_{}", "ghp", "ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789");
        let secret = secret.as_str();
        let root = format!("/work/{secret}");
        let hook = HookInput {
            cwd: format!("{root}/sub"),
            ..hook_with("Read", json!({ "file_path": "/a.rs" }), None, None)
        };
        let placed = in_project(map_tool_use(&hook), &hook, &root);
        let repo_id = placed.scope_ids.repo_id.unwrap();
        let cwd = placed.provenance.unwrap()["cwd"]
            .as_str()
            .unwrap()
            .to_string();
        // No values in the messages: CodeQL rust/cleartext-logging (as in #13).
        assert!(!repo_id.contains(secret), "repoId kept the secret");
        assert!(!cwd.contains(secret), "provenance.cwd kept the secret");
        assert!(repo_id.starts_with("/work/") && cwd.ends_with("/sub"));
    }
}
