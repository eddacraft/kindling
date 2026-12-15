//! Content filtering, based on the **adapter** filter at
//! `packages/kindling-adapter-claude-code/src/claude-code/filter.ts`.
//!
//! # Why not `kindling-filter`?
//!
//! The `kindling-filter` crate ports the **plugin hook** filter
//! (`plugins/kindling-claude-code/hooks/lib/filter.js`), which is a *different*
//! implementation from the adapter filter: different length limits (10k vs
//! 50k/10k), a different truncation notice (`\n[Truncated N chars]` vs
//! `\n\n[Truncated N characters]`), compact vs pretty `JSON.stringify`, a
//! noisy-tool special case, and different secret-pattern thresholds.
//!
//! What the production Node hooks actually *stored* went through the adapter
//! mapping (`mapping.ts`), which calls the adapter `filter.ts`. To reproduce the
//! stored observations byte-for-byte we must mirror the adapter filter, so this
//! module ports `filter.ts` rather than reusing `kindling-filter`. See the
//! crate-level docs and the final report for the full rationale.
//!
//! All lengths are measured in **UTF-16 code units**, matching JavaScript's
//! `String.prototype.length` / `substring`. When a truncation boundary falls
//! inside a surrogate pair we round the prefix down to the previous char
//! boundary (a lone surrogate could not survive a JSON round-trip anyway) while
//! still reporting the UTF-16 count JS would.

use std::sync::OnceLock;

use regex::Regex;

/// Maximum content length before truncation (UTF-16 code units).
///
/// Mirrors `MAX_CONTENT_LENGTH` in `filter.ts`. It is the default cap for
/// `filterContent` when no explicit length is given. The hook call sites always
/// pass an explicit limit (10k for user prompts, 5k for subagent output, [`MAX_RESULT_LENGTH`]
/// for Bash results), so this is exported for contract documentation and parity
/// tests rather than used by the dispatcher.
#[allow(dead_code)]
pub const MAX_CONTENT_LENGTH: usize = 50_000;

/// Maximum result length for tool results (UTF-16 code units).
/// Mirrors `MAX_RESULT_LENGTH` in `filter.ts`.
pub const MAX_RESULT_LENGTH: usize = 10_000;

/// Parity-only skip list from the filter port (`SKIP_RESULT_TOOLS`); not
/// reached by hook capture.
///
/// Hook capture never reaches this list: only Bash results go through
/// [`filter_tool_result`] (see the capture contract on
/// `hook::mapping::format_tool_content`). It is kept for parity with the
/// filter port.
const SKIP_RESULT_TOOLS: &[&str] = &["WebSearch"];

const SECRET_ASSIGNMENT_KEY: &str = concat!(
    r#"['"]?(?:[A-Za-z0-9_-]*(?:api[-_]?key|apikey|token|secret|password|passwd|pwd)[A-Za-z0-9_-]*"#,
    r#"|(?:private|access|auth|client|signing|encryption|ssh|master)[-_]?key)['"]?"#,
);

// An unfinished quote or escape consumes through end of input so only
// the redaction marker survives.
const DOUBLE_QUOTED_FRAGMENT: &str = r#""(?:\\[\s\S]|[^"\\])*(?:"|\\?\z)"#;
const SINGLE_QUOTED_TEXT_FRAGMENT: &str = r#"'(?:\\[\s\S]|[^'\\])*(?:'|\\?\z)"#;
const SINGLE_QUOTED_SHELL_FRAGMENT: &str = r#"'[^']*(?:'|\z)"#;
const ESCAPED_FRAGMENT: &str = r"\\(?:[\s\S]|\z)";

fn protected_assignment_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        // Structural punctuation separates free-form assignments, including
        // adjacent JSON fields. Inside quotes it is part of the value.
        let bare = r#"[^\s'"\\,;|&()<>{}\[\]]"#;
        let protected = format!(
            "(?:{DOUBLE_QUOTED_FRAGMENT}|{SINGLE_QUOTED_TEXT_FRAGMENT}|{ESCAPED_FRAGMENT})"
        );
        // Let the URL sanitizer handle URL spans that start before a key.
        // A value that encloses a URL still matches from its assignment key.
        Regex::new(&format!(
            r"(?:{})|(?i:(?P<key>{SECRET_ASSIGNMENT_KEY})\s*[:=]\s*{bare}*{protected}(?:{protected}|{bare})*)",
            url_in_text_regex().as_str()
        ))
        .expect("protected assignment regex compiles")
    })
}

/// Mask full quoted and escaped values while the original delimiters are intact.
fn mask_protected_assignments(content: &str) -> std::borrow::Cow<'_, str> {
    redact_assignments(protected_assignment_regex(), content)
}

fn redact_assignments<'a>(pattern: &Regex, content: &'a str) -> std::borrow::Cow<'a, str> {
    pattern.replace_all(content, |caps: &regex::Captures<'_>| {
        let Some(key) = caps.name("key") else {
            return caps[0].to_owned();
        };
        let prefix = caps.name("pre").map_or("", |pre| pre.as_str());
        format!("{prefix}{}=[REDACTED]", key.as_str())
    })
}

/// The adapter's `SECRET_PATTERNS`, in application order.
///
/// These differ from the plugin filter's patterns (which `kindling-filter`
/// uses). The assignment rule recognizes quoted values and escaped
/// delimiters. The "generic API token" pattern
/// (`\b(?=…)(?=…)[A-Za-z0-9]{32,}\b`) is rewritten without lookahead into an
/// equivalent that matches a 32+ alphanumeric run containing at least one digit
/// and at least one letter (see `GENERIC_TOKEN`).
fn secret_patterns() -> &'static [Regex] {
    static PATTERNS: OnceLock<Vec<Regex>> = OnceLock::new();
    PATTERNS.get_or_init(|| {
        let assignment = format!(
            r#"(?i){SECRET_ASSIGNMENT_KEY}\s*[:=]\s*(?:\[REDACTED(?:_SECRET)?\](?P<separator>[\s,;|&()<>{{}}\[\]]|\z)|[^\s'"]+)"#
        );
        [
            assignment.as_str(),
            // AWS keys.
            r#"(?:AWS|aws)[-_]?(?:SECRET|secret)[-_]?(?:ACCESS|access)[-_]?(?:KEY|key)\s*[:=]\s*['"]?[A-Za-z0-9/+=]{40}['"]?"#,
            // Generic API tokens — see GenericToken below (lookahead-free).
            // Placeholder index 2; replaced by the custom matcher in mask/contains.
            r"\b[A-Za-z0-9]{32,}\b",
            // Bearer tokens.
            r"(?i)Bearer\s+[A-Za-z0-9\-._~+/]+=*",
            // Basic auth.
            r"(?i)Basic\s+[A-Za-z0-9+/]+=*",
            // Anthropic API keys.
            r"sk-ant-[A-Za-z0-9\-_]{90,}",
            // OpenAI API keys.
            r"sk-[A-Za-z0-9]{48,}",
            // GitHub tokens (PAT, OAuth, app, refresh).
            r"gh[pousr]_[A-Za-z0-9]{36,}",
            // AWS access key IDs.
            r"AKIA[0-9A-Z]{16}",
        ]
        .iter()
        .map(|pattern| Regex::new(pattern).expect("secret pattern compiles"))
        .collect()
    })
}

/// Index of the lookahead-rewritten "generic API token" pattern in
/// [`secret_patterns`]. It matches any 32+ alphanumeric run; we additionally
/// require (in code) at least one digit AND at least one letter to match the
/// original `(?=.*[0-9])(?=.*[A-Za-z])` lookaheads.
const GENERIC_TOKEN_IDX: usize = 2;
/// Bearer tokens. Base64 padding is `=`, so this match must not be split on `=`.
const BEARER_TOKEN_IDX: usize = 3;
/// Basic credentials. Same padding rule as [`BEARER_TOKEN_IDX`].
const BASIC_AUTH_IDX: usize = 4;

/// Whether a candidate generic-token match has both a digit and a letter, per
/// the original JS lookaheads.
fn generic_token_qualifies(s: &str) -> bool {
    s.bytes().any(|b| b.is_ascii_digit()) && s.bytes().any(|b| b.is_ascii_alphabetic())
}

/// True if the content matches any known secret pattern. Mirrors
/// `containsSecrets`.
pub fn contains_secrets(content: &str) -> bool {
    protected_assignment_regex()
        .captures_iter(content)
        .any(|caps| caps.name("key").is_some())
        || contains_simple_secrets(content)
}

fn contains_simple_secrets(content: &str) -> bool {
    for (idx, pattern) in secret_patterns().iter().enumerate() {
        if idx == GENERIC_TOKEN_IDX {
            if pattern
                .find_iter(content)
                .any(|m| generic_token_qualifies(m.as_str()))
            {
                return true;
            }
        } else if pattern.is_match(content) {
            return true;
        }
    }
    false
}

/// Mask secrets in content, mirroring the adapter `maskSecrets` replacement
/// callback for key/value assignments: a match containing `:` or `=` becomes
/// everything before the first separator plus `=[REDACTED]`. Bearer and Basic
/// matches are replaced wholesale. Their base64 padding contains `=`, and
/// splitting on that `=` would keep the credential. Every other match becomes
/// `[REDACTED]`.
///
/// This is a cleartext-logging sanitizer. CodeQL is taught that via
/// `.github/codeql/extensions/kindling-rust`.
pub fn mask_secrets(content: &str) -> String {
    mask_simple_secrets(mask_protected_assignments(content).into_owned())
}

fn mask_simple_secrets(mut masked: String) -> String {
    for (idx, pattern) in secret_patterns().iter().enumerate() {
        masked = pattern
            .replace_all(&masked, |caps: &regex::Captures<'_>| {
                let matched = &caps[0];
                if idx == GENERIC_TOKEN_IDX && !generic_token_qualifies(matched) {
                    // Not a real match for the lookahead-gated pattern: leave it.
                    return matched.to_string();
                }
                let mut replacement = redact_secret_match(idx, matched);
                if let Some(separator) = caps.name("separator") {
                    replacement.push_str(separator.as_str());
                }
                replacement
            })
            .into_owned();
    }
    masked
}

fn redact_secret_match(pattern_idx: usize, matched: &str) -> String {
    if pattern_idx == BEARER_TOKEN_IDX || pattern_idx == BASIC_AUTH_IDX {
        return "[REDACTED]".to_string();
    }
    match matched.find([':', '=']) {
        Some(sep) => format!("{}=[REDACTED]", &matched[..sep]),
        None => "[REDACTED]".to_string(),
    }
}

/// Truncate content to `max_length` UTF-16 code units, appending the adapter
/// notice (`\n\n[Truncated N characters]`) when content was cut. Mirrors
/// `truncateContent` with `showTruncationNotice = true`.
pub fn truncate_content(content: &str, max_length: usize) -> String {
    let (prefix, total_units) = utf16_prefix(content, max_length);
    if total_units <= max_length {
        return content.to_string();
    }
    let remaining = total_units - max_length;
    format!("{prefix}\n\n[Truncated {remaining} characters]")
}

/// Filter content with all safety rules: mask secrets when detected, sanitize
/// URLs carrying credentials/queries/fragments, then truncate to `max_length`.
/// Mirrors `filterContent` (with `maskSecrets` defaulting on).
pub fn filter_content(content: &str, max_length: usize) -> String {
    let protected = mask_protected_assignments(content);
    let url_clean = sanitize_urls_in_text(&protected);
    let filtered = if contains_simple_secrets(&url_clean) {
        mask_simple_secrets(url_clean)
    } else {
        url_clean
    };
    truncate_content(&filtered, max_length)
}

/// Strip userinfo (`user:pass@`), query strings (`?...`), and fragments
/// (`#...`) from a URL string, then mask any secrets remaining in the host or
/// path. Clean URLs (no userinfo, query, or fragment) pass through unchanged.
pub fn sanitize_url(url: &str) -> String {
    let stripped = strip_url_sensitive_parts(url);
    if contains_secrets(&stripped) {
        mask_secrets(&stripped)
    } else {
        stripped
    }
}

fn strip_url_sensitive_parts(url: &str) -> String {
    let without_fragment = url.split('#').next().unwrap_or(url);
    let without_query = without_fragment
        .split('?')
        .next()
        .unwrap_or(without_fragment);

    if let Some((scheme, rest)) = without_query.split_once("://") {
        let (authority, path) = match rest.find('/') {
            Some(idx) => (&rest[..idx], &rest[idx..]),
            None => (rest, ""),
        };
        let host = authority.rsplit('@').next().unwrap_or(authority);
        if host.is_empty() {
            return String::new();
        }
        format!("{scheme}://{host}{path}")
    } else if let Some(rest) = without_query.strip_prefix("//") {
        let (authority, path) = match rest.find('/') {
            Some(idx) => (&rest[..idx], &rest[idx..]),
            None => (rest, ""),
        };
        let host = authority.rsplit('@').next().unwrap_or(authority);
        if host.is_empty() {
            return String::new();
        }
        format!("//{host}{path}")
    } else {
        let (authority, path) = match without_query.find('/') {
            Some(idx) => (&without_query[..idx], &without_query[idx..]),
            None => (without_query, ""),
        };
        let host = authority.rsplit('@').next().unwrap_or(authority);
        format!("{host}{path}")
    }
}

fn url_in_text_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        // Match IP literals as a unit. Leave other closing brackets as
        // boundaries, including those in redaction markers.
        Regex::new(concat!(
            r#"[a-zA-Z][a-zA-Z0-9+.-]*://(?:"#,
            r#"\[(?:[0-9A-Fa-f:.]+(?:%25(?:[a-zA-Z0-9._~-]|%[0-9A-Fa-f]{2})+)?|"#,
            r#"[vV][0-9A-Fa-f]+\.[a-zA-Z0-9._~!$&'()*+,;=:-]+)\]|[^\s'"<>)\]])+"#,
        ))
        .expect("url regex compiles")
    })
}

/// Sanitize any `scheme://...` URLs embedded in `text` that carry userinfo,
/// query parameters, or fragments, while leaving clean URLs untouched.
pub fn sanitize_urls_in_text(text: &str) -> String {
    if !text.contains("://") {
        return text.to_string();
    }
    url_in_text_regex()
        .replace_all(text, |caps: &regex::Captures<'_>| {
            let raw = &caps[0];
            let trimmed = raw.trim_end_matches(['.', ',', ';', ':']);
            let trailing = &raw[trimmed.len()..];
            let has_sensitive_url_parts = trimmed.contains('?')
                || trimmed.contains('#')
                || trimmed
                    .split_once("://")
                    .map(|(_, rest)| {
                        let authority = rest.split('/').next().unwrap_or(rest);
                        authority.contains('@')
                    })
                    .unwrap_or(false);
            if !has_sensitive_url_parts {
                return raw.to_string();
            }
            let cleaned = strip_url_sensitive_parts(trimmed);
            format!("{cleaned}{trailing}")
        })
        .into_owned()
}

fn command_assignment_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        let bare = r#"[^\s'"\\;|&)]"#;
        let url = url_in_text_regex().as_str();
        // Shield a quoted URL without consuming shell separators after an
        // unquoted URL, where another assignment can follow.
        Regex::new(&format!(
            r#""(?:{url})"|'(?:{url})'|(?:^|(?P<pre>[\s;|&(]))(?P<key>[A-Za-z_][A-Za-z0-9_]*)=(?:{DOUBLE_QUOTED_FRAGMENT}|{SINGLE_QUOTED_SHELL_FRAGMENT}|{ESCAPED_FRAGMENT}|{bare})+"#
        ))
        .expect("command assignment regex compiles")
    })
}

/// Redact shell variable assignments (`VAR=value` -> `VAR=[REDACTED]`) in a
/// command or argument string while preserving variable names and surrounding
/// tokens. CLI flags (`--flag=value`) start with `-` and are left untouched
/// unless matched by [`mask_secrets`].
pub fn sanitize_command_assignments(text: &str) -> String {
    if !text.contains('=') {
        return text.to_string();
    }
    redact_assignments(command_assignment_regex(), text).into_owned()
}

/// Extract the executable/command name from a shell command string, skipping
/// leading environment variable assignments (`VAR=value`), command separators
/// (`;`, `&&`, `||`, `|`, `&`), and `env` wrappers with their options and
/// option operands (see [`skip_env_arguments`]). Returns `None` when the
/// command consists solely of variable assignments, when the remaining token
/// itself carries a secret or assignment, or when an `env` wrapper's options
/// leave the executable ambiguous.
pub fn extract_command_name(command: Option<&str>) -> Option<String> {
    let command = command?;
    let tokens = shell_tokens(command.trim());
    let mut idx = 0;

    while idx < tokens.len() {
        let tok = tokens[idx].as_str();
        if is_shell_operator(tok) || is_shell_assignment(tok) {
            idx += 1;
            continue;
        }
        if tok == "env" {
            let look = skip_env_arguments(&tokens, idx + 1)?;
            let names_command = look < tokens.len() && !is_shell_operator(&tokens[look]);
            if names_command {
                idx = look;
                continue;
            }
            if look > idx + 1 {
                // `env` with options or assignments but no command only
                // prints the environment; the next command after a shell
                // operator is not what this one runs, so decline.
                return None;
            }
        }
        break;
    }

    let candidate = tokens.get(idx)?.as_str();
    if candidate.is_empty()
        || is_shell_operator(candidate)
        || is_shell_assignment(candidate)
        || candidate.contains('=')
        || contains_secrets(candidate)
    {
        return None;
    }

    let cleaned = sanitize_urls_in_text(candidate);
    if cleaned.is_empty() || cleaned == "[REDACTED]" || contains_secrets(&cleaned) {
        return None;
    }
    Some(cleaned)
}

/// Skip the options and `NAME=VALUE` assignments that follow an `env` word,
/// starting at `start`, and return the index of the first word after them.
///
/// Options that take an operand consume it, attached (`-uFOO`,
/// `--unset=FOO`) or as the next word (`-u FOO`, `--unset FOO`). The
/// recognised options are the union of GNU and BSD `env`: `-i`/`-`, `-0`, `-v`,
/// `-a`, `-u`, `-C`, `-P`, and the GNU long forms. Option parsing stops at
/// `--`, at `-`, or at the first assignment or other word, as `env` itself
/// does (it parses options with a leading `+`).
///
/// Returns `None` when the executable cannot be placed with certainty: an
/// unknown or abbreviated option, a missing operand, `-S`/`--split-string`
/// (the command is inside the string), `--help`/`--version` (nothing runs),
/// or a dash word after option parsing has stopped.
fn skip_env_arguments(tokens: &[String], start: usize) -> Option<usize> {
    let mut look = start;
    let mut options_done = false;
    while let Some(tok) = tokens.get(look).map(String::as_str) {
        if is_shell_assignment(tok) {
            options_done = true;
            look += 1;
            continue;
        }
        if !tok.starts_with('-') {
            break;
        }
        if options_done {
            return None;
        }
        look += 1;
        if tok == "--" || tok == "-" {
            options_done = true;
            continue;
        }
        let takes_next_word = match tok.strip_prefix("--") {
            Some(long) => env_long_option_takes_next_word(long)?,
            None => env_short_options_take_next_word(&tok[1..])?,
        };
        if takes_next_word {
            match tokens.get(look) {
                Some(operand) if !is_shell_operator(operand) => look += 1,
                _ => return None,
            }
        }
    }
    Some(look)
}

/// For a GNU long `env` option (without its leading `--`), whether it takes
/// the next word as its operand. `None` declines: unknown or abbreviated
/// options, `--split-string`, and options after which no command runs.
fn env_long_option_takes_next_word(option: &str) -> Option<bool> {
    let (name, value) = match option.split_once('=') {
        Some((name, value)) => (name, Some(value)),
        None => (option, None),
    };
    match name {
        "argv0" | "unset" | "chdir" => Some(value.is_none()),
        "block-signal" | "default-signal" | "ignore-signal" => Some(false),
        "ignore-environment" | "null" | "debug" | "list-signal-handling" if value.is_none() => {
            Some(false)
        }
        _ => None,
    }
}

/// For a cluster of short `env` options (without the leading `-`), whether
/// the last one takes the next word as its operand. An operand-taking option
/// followed by more characters has its operand attached. `None` declines:
/// unknown options and `-S`.
fn env_short_options_take_next_word(cluster: &str) -> Option<bool> {
    for (pos, flag) in cluster.char_indices() {
        match flag {
            'i' | '0' | 'v' => {}
            'a' | 'u' | 'C' | 'P' => return Some(pos + flag.len_utf8() == cluster.len()),
            _ => return None,
        }
    }
    Some(false)
}

fn is_shell_operator(tok: &str) -> bool {
    matches!(tok, ";" | "|" | "||" | "&" | "&&")
}

fn is_shell_assignment(tok: &str) -> bool {
    let Some((name, _)) = tok.split_once('=') else {
        return false;
    };
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn shell_tokens(input: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut chars = input.chars().peekable();

    while let Some(&ch) = chars.peek() {
        if ch.is_whitespace() {
            if !current.is_empty() {
                tokens.push(std::mem::take(&mut current));
            }
            chars.next();
            continue;
        }
        if matches!(ch, ';' | '|' | '&') {
            if !current.is_empty() {
                tokens.push(std::mem::take(&mut current));
            }
            let op = chars.next().unwrap();
            let mut op_str = String::from(op);
            if matches!(op, '|' | '&') && chars.peek() == Some(&op) {
                op_str.push(chars.next().unwrap());
            }
            tokens.push(op_str);
            continue;
        }
        match ch {
            '\'' => {
                current.push(chars.next().unwrap());
                for c in chars.by_ref() {
                    current.push(c);
                    if c == '\'' {
                        break;
                    }
                }
            }
            '"' => {
                current.push(chars.next().unwrap());
                while let Some(c) = chars.next() {
                    current.push(c);
                    if c == '\\' {
                        if let Some(escaped) = chars.next() {
                            current.push(escaped);
                        }
                    } else if c == '"' {
                        break;
                    }
                }
            }
            '\\' => {
                current.push(chars.next().unwrap());
                if let Some(escaped) = chars.next() {
                    current.push(escaped);
                }
            }
            _ => {
                current.push(chars.next().unwrap());
            }
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

/// Whether a tool's result should be captured. Mirrors `shouldCaptureToolResult`.
pub fn should_capture_tool_result(tool_name: &str) -> bool {
    !SKIP_RESULT_TOOLS.contains(&tool_name)
}

/// Filter a tool result for storage. Mirrors `filterToolResult`:
/// - skip-result tools → `Some("[Result not captured]")`;
/// - null/absent result → `None`;
/// - string result → used as-is;
/// - any other JSON value → `JSON.stringify(result, null, 2)` (two-space pretty
///   print).
///
/// The chosen string is then run through [`filter_content`] with `max_length`.
pub fn filter_tool_result(
    tool_name: &str,
    result: Option<&serde_json::Value>,
    max_length: usize,
) -> Option<String> {
    if !should_capture_tool_result(tool_name) {
        return Some("[Result not captured]".to_string());
    }
    let result = match result {
        Some(serde_json::Value::Null) | None => return None,
        Some(v) => v,
    };
    let result_str = match result {
        serde_json::Value::String(s) => s.clone(),
        other => serde_json::to_string_pretty(other).unwrap_or_else(|_| other.to_string()),
    };
    Some(filter_content(&result_str, max_length))
}

/// Longest prefix of `content` that fits in `max_units` UTF-16 code units
/// without splitting a surrogate pair, plus the total UTF-16 length.
fn utf16_prefix(content: &str, max_units: usize) -> (&str, usize) {
    let mut units = 0;
    for (byte_idx, ch) in content.char_indices() {
        let ch_units = ch.len_utf16();
        if units + ch_units > max_units {
            let total = units
                + content[byte_idx..]
                    .chars()
                    .map(char::len_utf16)
                    .sum::<usize>();
            return (&content[..byte_idx], total);
        }
        units += ch_units;
    }
    (content, units)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn short_content_unchanged() {
        assert_eq!(filter_content("hello", 50_000), "hello");
    }

    #[test]
    fn truncation_uses_adapter_notice() {
        let content = "x".repeat(15);
        assert_eq!(
            truncate_content(&content, 10),
            format!("{}\n\n[Truncated 5 characters]", "x".repeat(10))
        );
    }

    #[test]
    fn utf16_length_like_javascript() {
        // "🦀🦀🦀".length === 6 in JS.
        let content = "🦀🦀🦀";
        assert_eq!(truncate_content(content, 6), content);
        assert_eq!(
            truncate_content(content, 4),
            "🦀🦀\n\n[Truncated 2 characters]"
        );
    }

    #[test]
    fn bash_string_result_passes_through() {
        assert_eq!(
            filter_tool_result("Bash", Some(&json!("output line")), MAX_RESULT_LENGTH),
            Some("output line".to_string())
        );
    }

    #[test]
    fn bash_object_result_is_pretty_json() {
        let r = json!({ "exitCode": 0 });
        assert_eq!(
            filter_tool_result("Bash", Some(&r), MAX_RESULT_LENGTH),
            Some("{\n  \"exitCode\": 0\n}".to_string())
        );
    }

    #[test]
    fn websearch_result_not_captured() {
        assert_eq!(
            filter_tool_result("WebSearch", Some(&json!("anything")), MAX_RESULT_LENGTH),
            Some("[Result not captured]".to_string())
        );
    }

    #[test]
    fn null_result_is_none() {
        assert_eq!(
            filter_tool_result("Bash", Some(&serde_json::Value::Null), MAX_RESULT_LENGTH),
            None
        );
        assert_eq!(filter_tool_result("Bash", None, MAX_RESULT_LENGTH), None);
    }

    #[test]
    fn secret_assignment_is_masked() {
        let masked = filter_content("api_key=supersecretvalue123", 50_000);
        // Do not interpolate `masked` into the assert message: CodeQL treats
        // that as rust/cleartext-logging (#11, #12) even after mask_secrets.
        assert!(
            masked.contains("[REDACTED]"),
            "secret assignment should be redacted"
        );
        assert!(
            !masked.contains("supersecretvalue123"),
            "plaintext secret must not remain"
        );
    }

    #[test]
    fn inline_url_sanitizer_preserves_bracketed_hosts() {
        let text = "see http://[2001:db8::1]/path?query=example now";
        assert_eq!(
            sanitize_urls_in_text(text),
            "see http://[2001:db8::1]/path now"
        );
        for host in ["[fe80::1%25zone]", "[v1.local]"] {
            assert_eq!(
                sanitize_urls_in_text(&format!("http://{host}/path?query=example")),
                format!("http://{host}/path")
            );
        }
        let clean = "see [http://[::1]/path] now";
        assert_eq!(sanitize_urls_in_text(clean), clean);
        assert_eq!(
            sanitize_command_assignments("http://[::1]/path;SETTING=value run"),
            "http://[::1]/path;SETTING=[REDACTED] run"
        );
    }

    #[test]
    fn quoted_assignments_mask_the_whole_value() {
        for text in [
            r#"password="two words" remaining"#,
            r#"password='two words' remaining"#,
            r#"password="word \" word" remaining"#,
            r#"password='word \' word' remaining"#,
            r#"password=start"middle words"'last words' remaining"#,
            r#"password='two'\'' words' remaining"#,
            r#"password="https://example.test/?x=part\" another word" remaining"#,
        ] {
            assert_eq!(
                filter_content(text, MAX_CONTENT_LENGTH),
                "password=[REDACTED] remaining"
            );
        }
        let unfinished = "password=\"two words\nand another line\\";
        assert_eq!(mask_secrets(unfinished), "password=[REDACTED]");
        assert_eq!(
            mask_secrets(r#"{"password":"two words","note":"kept"}"#),
            r#"{"password"=[REDACTED],"note":"kept"}"#
        );
        assert_eq!(
            mask_secrets("password=[REDACTED]suffix"),
            "password=[REDACTED]"
        );
        assert_eq!(
            filter_content(
                r#"visit "https://example.test/?token=placeholder" then continue"#,
                MAX_CONTENT_LENGTH
            ),
            r#"visit "https://example.test/" then continue"#
        );
    }

    #[test]
    fn tool_capture_sanitizes_adjacent_and_unfinished_assignment_fragments() {
        use crate::hook::{map_capture, HookInput, HookType};

        for (command, captured) in [
            (
                r#"SETTING=start"two words"'and more' next"#,
                "$ SETTING=[REDACTED] next",
            ),
            (
                r#"SETTING="first fragment"'unfinished fragment"#,
                "$ SETTING=[REDACTED]",
            ),
            (r#"SETTING='bare\' next"#, "$ SETTING=[REDACTED] next"),
            (
                r#"tool "https://example.test/?a=example&token=placeholder" next"#,
                r#"$ tool "https://example.test/" next"#,
            ),
        ] {
            let input = HookInput {
                tool_name: Some("Bash".into()),
                tool_input: Some(json!({ "command": command })),
                ..HookInput::default()
            };
            let observation = map_capture(HookType::PostToolUse, &input).unwrap();
            assert!(observation.content.contains(captured));
            assert!(!observation.content.contains(" fragment"));
        }
    }

    #[test]
    fn padded_basic_auth_is_fully_masked() {
        let masked = mask_secrets("Authorization: Basic abcdefghij==");
        assert_eq!(masked, "Authorization: [REDACTED]");
    }

    #[test]
    fn padded_bearer_is_fully_masked() {
        let masked = mask_secrets("Authorization: Bearer abcdefghij==");
        assert_eq!(masked, "Authorization: [REDACTED]");
    }

    #[test]
    fn unpadded_bearer_is_fully_masked() {
        let masked = mask_secrets("Authorization: Bearer abcdefghijklmnopqrstuvwxyz");
        assert_eq!(masked, "Authorization: [REDACTED]");
    }

    /// `env` command lines and the executable each must record (#541).
    const ENV_WRAPPER_CASES: &[(&str, Option<&str>)] = &[
        // Existing behaviour that must hold.
        ("ls -la", Some("ls")),
        ("env", Some("env")),
        ("env | grep PATH", Some("env")),
        ("env ls", Some("ls")),
        ("env FOO=1 ls", Some("ls")),
        ("env -i ls", Some("ls")),
        ("env -i FOO=1 ls", Some("ls")),
        ("env - ls", Some("ls")),
        ("env -0 -v ls", Some("ls")),
        ("env --ignore-environment ls", Some("ls")),
        ("env FOO=1", None),
        ("env -i", None),
        // GNU and BSD short options with a separate operand.
        ("env -u FOO ls", Some("ls")),
        ("env -C /tmp ls", Some("ls")),
        ("env -P /usr/bin ls", Some("ls")),
        ("env -u FOO -u BAR FOO2=1 ls -l", Some("ls")),
        ("env -i -C /tmp FOO=1 make test", Some("make")),
        // Attached short operands and clustered flags.
        ("env -uFOO ls", Some("ls")),
        ("env -C/tmp ls", Some("ls")),
        ("env -iu FOO ls", Some("ls")),
        ("env -iuFOO ls", Some("ls")),
        ("env -0iv ls", Some("ls")),
        // GNU long options, with `=` or a separate word.
        ("env --unset=FOO ls", Some("ls")),
        ("env --unset FOO ls", Some("ls")),
        ("env --chdir=/tmp ls", Some("ls")),
        ("env --chdir /tmp ls", Some("ls")),
        ("env --null --debug ls", Some("ls")),
        ("env --default-signal ls", Some("ls")),
        ("env --default-signal=PIPE ls", Some("ls")),
        ("env --ignore-signal=INT ls", Some("ls")),
        ("env --block-signal ls", Some("ls")),
        ("env --list-signal-handling ls", Some("ls")),
        // GNU -a/--argv0 renames argv[0]; the executable is still COMMAND.
        ("env -a name ls", Some("ls")),
        ("env --argv0=name ls", Some("ls")),
        ("env --argv0 name ls", Some("ls")),
        // `--` ends option parsing; assignments may still follow.
        ("env -- ls", Some("ls")),
        ("env -u FOO -- ls", Some("ls")),
        ("env -i -- FOO=1 ls", Some("ls")),
        // Nested wrappers.
        ("env -u FOO env -C /tmp ls", Some("ls")),
        // A later command after a separator is still reached.
        ("env -u FOO ls && cargo build", Some("ls")),
        // -S / --split-string hides the command inside a string: decline.
        ("env -S 'ls -l'", None),
        ("env -S\"ls -l\"", None),
        ("env -iS 'ls -l'", None),
        ("env --split-string='ls -l'", None),
        ("env --split-string 'ls -l'", None),
        // Missing or malformed operands: env runs nothing, so decline.
        ("env -u", None),
        ("env -C", None),
        ("env --unset", None),
        ("env -u ; ls", None),
        ("env -u && ls", None),
        // env with arguments but no command: decline, don't record the
        // command after the operator.
        ("env -u FOO | grep PATH", None),
        ("env -C /tmp && make", None),
        ("env -i | grep PATH", None),
        ("env FOO=1 ; ls", None),
        // Unknown or ambiguous options: decline rather than guess.
        ("env -x FOO ls", None),
        ("env --unknown FOO ls", None),
        ("env --uns FOO ls", None),
        ("env -L user ls", None),
        // Option parsing stops at the first assignment or a lone `-`, so
        // a later dash word would be run as the command: decline.
        ("env FOO=1 -u BAR ls", None),
        ("env - -u BAR ls", None),
        ("env -- -u BAR ls", None),
        ("env --help", None),
        ("env --version", None),
    ];

    /// `env` options that take an operand must consume it, so the operand is
    /// never recorded as the executable (#541). Anything the parser cannot
    /// place with certainty declines (`None`) rather than guessing.
    #[test]
    fn env_wrapper_skips_option_operands_or_declines() {
        for (command, expected) in ENV_WRAPPER_CASES {
            assert_eq!(
                extract_command_name(Some(command)).as_deref(),
                *expected,
                "command: {command}"
            );
        }
    }

    /// kindling-service keeps its own copy of this extractor for clients that
    /// send it a full command line in `provenance.command`. Run the #541 table
    /// through the service's public sanitizer and require the same result as
    /// the hook, so the two copies cannot drift apart again (#653).
    #[test]
    fn service_extractor_agrees_with_hook() {
        for (command, expected) in ENV_WRAPPER_CASES {
            let mut observation: kindling_types::Observation = serde_json::from_value(json!({
                "id": "obs-653",
                "kind": "command",
                "content": "",
                "provenance": { "command": command },
                "ts": 0,
                "scopeIds": {},
                "redacted": false,
            }))
            .unwrap();
            kindling_service::filter::sanitize_observation_with_evidence(&mut observation);
            let service = observation
                .provenance
                .get("command")
                .and_then(|v| v.as_str());
            let hook = extract_command_name(Some(command));
            assert_eq!(service, hook.as_deref(), "command: {command}");
            assert_eq!(service, *expected, "command: {command}");
        }
    }
}
