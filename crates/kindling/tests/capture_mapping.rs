//! Byte-for-byte capture-mapping parity against the Node adapter.
//!
//! `tests/fixtures/capture-cases.json` is generated from the REAL Node adapter
//! (`packages/kindling-adapter-claude-code/src/claude-code/*.ts`) by
//! `tests/fixtures/generate-fixtures.mjs` (run via tsx). Each case carries the
//! stdin-shaped `hookInput`, the `hookType`, and the `expected`
//! `{ kind, content, provenance, scopeIds }` Node produced.
//!
//! This test runs the Rust [`map_capture`] over each `hookInput` and asserts the
//! resulting observation's kind/content/provenance/scopeIds equal Node's,
//! compared as `serde_json::Value` (object key order is therefore NOT asserted —
//! see the known-gaps note in the crate docs about provenance key ordering).
//!
//! The one intended departure is `provenance.cwd` (#343), which Node never
//! wrote: it is checked against the input's `cwd` and removed before the
//! comparison. Every fixture's `cwd` is `/repo`, which is not a git directory,
//! so its project root (and so `scopeIds.repoId`) is `/repo` as in Node.

use kindling::hook::{map_capture, map_capture_in_project, HookInput, HookType};
use serde_json::Value;

const FIXTURES: &str = include_str!("fixtures/capture-cases.json");

#[derive(serde::Deserialize)]
struct Case {
    name: String,
    #[serde(rename = "hookType")]
    hook_type: String,
    #[serde(rename = "hookInput")]
    hook_input: Value,
    expected: Value,
}

#[test]
fn capture_mapping_matches_node_byte_for_byte() {
    let cases: Vec<Case> = serde_json::from_str(FIXTURES).expect("parse capture-cases.json");
    assert!(!cases.is_empty(), "fixtures should not be empty");

    for case in &cases {
        let hook_type = HookType::parse(&case.hook_type)
            .unwrap_or_else(|_| panic!("[{}] bad hookType {}", case.name, case.hook_type));
        let input: HookInput = serde_json::from_value(case.hook_input.clone())
            .unwrap_or_else(|e| panic!("[{}] deserialize hookInput: {e}", case.name));

        let observation = map_capture(hook_type, &input)
            .unwrap_or_else(|| panic!("[{}] expected an observation, got None", case.name));

        // `provenance.cwd` is the raw input cwd, and the only key Node lacks.
        let mut provenance = observation.provenance.unwrap_or_default();
        assert_eq!(
            provenance.remove("cwd"),
            Some(Value::String(input.cwd_or_process())),
            "[{}] provenance.cwd",
            case.name
        );

        // Project the Rust observation into the same shape the fixtures hold.
        let actual = serde_json::json!({
            "kind": observation.kind,
            "content": observation.content,
            "provenance": provenance,
            "scopeIds": observation.scope_ids,
        });

        assert_eq!(
            actual, case.expected,
            "[{}] mapping mismatch\n  expected: {}\n  actual:   {}",
            case.name, case.expected, actual
        );
    }
}

/// `map_capture_in_project` stores the given root as `repoId`, keeps the raw
/// cwd as `provenance.cwd`, and otherwise matches `map_capture`.
#[test]
fn map_capture_in_project_uses_the_given_root() {
    let input = HookInput {
        session_id: Some("s1".to_string()),
        cwd: "/work/repo/crates/sub".to_string(),
        tool_name: Some("Read".to_string()),
        tool_input: Some(serde_json::json!({ "file_path": "/a.rs" })),
        ..HookInput::default()
    };
    let placed =
        map_capture_in_project(HookType::PostToolUse, &input, "/work/repo").expect("observation");
    assert_eq!(placed.scope_ids.repo_id.as_deref(), Some("/work/repo"));
    assert_eq!(placed.scope_ids.session_id.as_deref(), Some("s1"));
    let provenance = placed.provenance.clone().unwrap();
    assert_eq!(
        provenance["cwd"],
        serde_json::json!("/work/repo/crates/sub")
    );

    // The resolving entry point differs only in the root it found: this cwd
    // does not exist, so its project root is the cwd itself.
    let resolved = map_capture(HookType::PostToolUse, &input).expect("observation");
    assert_eq!(
        resolved.scope_ids.repo_id.as_deref(),
        Some("/work/repo/crates/sub")
    );
    assert_eq!(resolved.content, placed.content);
    assert_eq!(resolved.provenance, placed.provenance);
}

#[test]
fn empty_user_prompt_maps_to_nothing() {
    let input = HookInput {
        session_id: Some("s1".to_string()),
        cwd: "/repo".to_string(),
        content: Some("   ".to_string()),
        ..HookInput::default()
    };
    assert!(map_capture(HookType::UserPromptSubmit, &input).is_none());
}

#[test]
fn whitespace_content_falls_back_to_prompt() {
    let input = HookInput {
        session_id: Some("s1".to_string()),
        cwd: "/repo".to_string(),
        content: Some("   ".to_string()),
        prompt: Some("Please refactor the parser.".to_string()),
        ..HookInput::default()
    };
    let obs = map_capture(HookType::UserPromptSubmit, &input).expect("observation");
    assert_eq!(obs.content, "Please refactor the parser.");
}

#[test]
fn failure_hook_defaults_missing_error() {
    // post-tool-use-failure with no tool_error/error → "Unknown error".
    let input = HookInput {
        session_id: Some("s1".to_string()),
        cwd: "/repo".to_string(),
        tool_name: Some("Bash".to_string()),
        tool_input: Some(serde_json::json!({ "command": "boom" })),
        ..HookInput::default()
    };
    let obs = map_capture(HookType::PostToolUseFailure, &input).expect("observation");
    // Fixture content is `$ boom` + a default error — no secrets. Do not
    // interpolate it into the assert message (CodeQL rust/cleartext-logging #13).
    assert!(
        obs.content.ends_with("Error: Unknown error"),
        "failure hook should default a missing error"
    );
    assert_eq!(obs.provenance.unwrap()["hasError"], serde_json::json!(true));
}

#[test]
fn lifecycle_hooks_map_to_none() {
    let input = HookInput {
        session_id: Some("s1".to_string()),
        cwd: "/repo".to_string(),
        ..HookInput::default()
    };
    for ht in [
        HookType::SessionStart,
        HookType::PreCompact,
        HookType::Stop,
        HookType::SessionEnd,
    ] {
        assert!(
            map_capture(ht, &input).is_none(),
            "{ht:?} should map to None"
        );
    }
}
