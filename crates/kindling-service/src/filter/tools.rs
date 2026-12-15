//! Tool-result capture rules.
//!
//! Ports `SKIP_TOOLS`, `NOISY_TOOLS`, `shouldCaptureTool`, `isNoisyTool`,
//! and `filterToolResult` from
//! `plugins/kindling-claude-code/hooks/lib/filter.js`.

use serde_json::Value;

use super::secrets::mask_secrets;
use super::truncate::{truncate, MAX_CONTENT_LENGTH, NOISY_TOOL_MAX_LENGTH};

/// Tools whose results are skipped entirely (too noisy to store).
const SKIP_TOOLS: &[&str] = &["WebSearch"];

/// Tools whose results are truncated more aggressively.
const NOISY_TOOLS: &[&str] = &["Grep", "Glob"];

/// True unless the tool's results are configured to be skipped.
pub fn should_capture_tool(tool_name: &str) -> bool {
    !SKIP_TOOLS.contains(&tool_name)
}

/// True if the tool's results get the tighter truncation limit.
pub fn is_noisy_tool(tool_name: &str) -> bool {
    NOISY_TOOLS.contains(&tool_name)
}

/// Filter a tool result for storage.
///
/// The checks run in this order, mirroring the Node.js `filterToolResult`:
///
/// 1. **Skipped tools** (`SKIP_TOOLS`, currently only `WebSearch`; see
///    [`should_capture_tool`]) always return
///    `Some("[Result not captured]")`. The result is never inspected, so
///    this holds even when it is absent (`None`) or `Value::Null`.
/// 2. **Absent results** on any other tool return `None`. `Value::Null`
///    counts as absent, mirroring the Node.js `null`/`undefined` check.
/// 3. **Everything else** is converted to a string, secret-masked with
///    [`mask_secrets`], and passed to [`truncate`] with a limit of
///    [`NOISY_TOOL_MAX_LENGTH`] for noisy tools ([`is_noisy_tool`]) or
///    [`MAX_CONTENT_LENGTH`] otherwise. Limits count UTF-16 code units, and
///    a cut result gets a `[Truncated N chars]` notice appended, so it can
///    run slightly past the limit.
///
/// So `None` in gives `None` out only for tools that are captured. A
/// caller that must tell "no result" apart from "result withheld" should
/// check [`should_capture_tool`] first.
///
/// String results are used as-is. Other values are serialized with
/// `serde_json::to_string`, matching the Node.js `JSON.stringify(result)`
/// call, with the caveat that object key order follows the `Value`'s map
/// order rather than JS insertion order.
pub fn filter_tool_result(tool_name: &str, result: Option<&Value>) -> Option<String> {
    if !should_capture_tool(tool_name) {
        return Some("[Result not captured]".to_string());
    }

    let result = match result {
        None | Some(Value::Null) => return None,
        Some(value) => value,
    };

    let result_str = match result {
        Value::String(s) => s.clone(),
        other => serde_json::to_string(other).unwrap_or_else(|_| other.to_string()),
    };

    let max_len = if is_noisy_tool(tool_name) {
        NOISY_TOOL_MAX_LENGTH
    } else {
        MAX_CONTENT_LENGTH
    };
    Some(truncate(&mask_secrets(&result_str), max_len))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const PLACEHOLDER: &str = "[Result not captured]";

    #[test]
    fn skipped_tool_returns_placeholder_even_without_a_result() {
        assert_eq!(
            filter_tool_result("WebSearch", None).as_deref(),
            Some(PLACEHOLDER)
        );
        assert_eq!(
            filter_tool_result("WebSearch", Some(&Value::Null)).as_deref(),
            Some(PLACEHOLDER)
        );
        assert_eq!(
            filter_tool_result("WebSearch", Some(&json!("results"))).as_deref(),
            Some(PLACEHOLDER)
        );
    }

    #[test]
    fn captured_tool_without_a_result_returns_none() {
        for tool in ["Bash", "Grep", "SomeUnknownTool"] {
            assert!(should_capture_tool(tool));
            assert_eq!(filter_tool_result(tool, None), None, "{tool}: None");
            assert_eq!(
                filter_tool_result(tool, Some(&Value::Null)),
                None,
                "{tool}: Value::Null"
            );
        }
    }

    #[test]
    fn captured_tool_with_a_result_is_masked_and_truncated() {
        assert_eq!(
            filter_tool_result("Bash", Some(&json!("export TOKEN=shhhhhhhh123456"))).as_deref(),
            Some("export TOKEN=[REDACTED]")
        );
        let long = "x".repeat(NOISY_TOOL_MAX_LENGTH + 100);
        let noisy = filter_tool_result("Grep", Some(&json!(long))).unwrap();
        let normal = filter_tool_result("Bash", Some(&json!(long))).unwrap();
        assert_eq!(
            noisy,
            format!(
                "{}\n[Truncated 100 chars]",
                "x".repeat(NOISY_TOOL_MAX_LENGTH)
            )
        );
        assert_eq!(normal, long, "default limit keeps the whole result");
    }
}
