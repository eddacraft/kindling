//! Secret detection and masking.
//!
//! Ports `SECRET_PATTERNS`, `containsSecrets`, and `maskSecrets` from
//! `plugins/kindling-claude-code/hooks/lib/filter.js`. Patterns are applied
//! in the same order with the same replacement semantics: a match containing
//! `:` or `=` is replaced by everything before the first separator plus
//! `=[REDACTED]`; any other match is replaced wholesale.

use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use kindling_types::{Observation, ObservationKind, RedactionEvidence, ScopeIds};
use regex::Regex;
use serde_json::{Map, Value};

/// A secret pattern plus the stable, machine-readable class it detects. The
/// class names are part of the redaction-evidence contract (KINTEG-006) and
/// must stay stable; they never carry matched substrings.
struct SecretPattern {
    /// Compiled detection regex.
    regex: Regex,
    /// Stable class identifier surfaced in [`RedactionEvidence::classes`].
    class: &'static str,
}

use crate::filter::rules::OBSERVATION_MASKING_RULES;

/// The secret patterns from the Node.js filter, in application order. The
/// regexes and their order are unchanged from the Node filter (so masked output
/// stays byte-for-byte identical); each is tagged with its evidence class.
fn secret_patterns() -> &'static [SecretPattern] {
    static PATTERNS: OnceLock<Vec<SecretPattern>> = OnceLock::new();
    PATTERNS.get_or_init(|| {
        OBSERVATION_MASKING_RULES
            .iter()
            .map(|(pattern, class)| SecretPattern {
                regex: Regex::new(pattern).expect("secret pattern compiles"),
                class,
            })
            .collect()
    })
}

/// True if the content matches any known secret pattern.
pub fn contains_secrets(content: &str) -> bool {
    secret_patterns()
        .iter()
        .any(|pattern| pattern.regex.is_match(content))
}

/// Mask secrets in content, mirroring the Node.js replacement callback.
///
/// Output is byte-for-byte identical to the Node filter (pinned by
/// `tests/node_fixtures.rs`); evidence is discarded. Prefer
/// [`mask_secrets_with_evidence`] when the caller needs redaction evidence.
///
/// This is a cleartext-logging sanitizer: matching secrets become
/// `[REDACTED]`. CodeQL is taught that via
/// `.github/codeql/extensions/kindling-rust`.
pub fn mask_secrets(content: &str) -> String {
    mask_secrets_with_evidence(content).0
}

/// Mask secrets and report redaction evidence derived from the *same* pass.
///
/// Returns the masked content plus a [`RedactionEvidence`] carrying the number
/// of masked matches and the distinct classes that matched (in detection
/// order). Because the evidence is produced by the masking pass itself, it
/// cannot be bypassed or drift from what was masked. The masked string is
/// identical to [`mask_secrets`].
///
/// The returned content string is a cleartext-logging sanitizer (same
/// replacement as [`mask_secrets`]). CodeQL is taught that via
/// `.github/codeql/extensions/kindling-rust`.
pub fn mask_secrets_with_evidence(content: &str) -> (String, RedactionEvidence) {
    let mut masked = content.to_string();
    let mut count: u32 = 0;
    let mut classes: Vec<String> = Vec::new();
    for pattern in secret_patterns() {
        let mut matched_this_pattern = false;
        masked = pattern
            .regex
            .replace_all(&masked, |caps: &regex::Captures<'_>| {
                count += 1;
                matched_this_pattern = true;
                let matched = &caps[0];
                match matched.find([':', '=']) {
                    Some(sep) if pattern.class != "bearerToken" && pattern.class != "basicAuth" => {
                        format!("{}=[REDACTED]", &matched[..sep])
                    }
                    _ => "[REDACTED]".to_string(),
                }
            })
            .into_owned();
        if matched_this_pattern {
            classes.push(pattern.class.to_string());
        }
    }
    (masked, RedactionEvidence { count, classes })
}

/// Sanitize all persisted fields of an [`Observation`] (`content`,
/// `provenance`, and `scope_ids`) at the service ingestion boundary, returning
/// the combined [`RedactionEvidence`] produced by secret masking across those
/// fields.
pub fn sanitize_observation_with_evidence(observation: &mut Observation) -> RedactionEvidence {
    let (_, mut redaction) = mask_secrets_with_evidence(&observation.content);
    observation.content = sanitize_observation_content(&observation.content, observation.kind);

    observation.provenance = sanitize_provenance_map(&observation.provenance, &mut redaction);
    observation.scope_ids = sanitize_scope_ids(&observation.scope_ids, &mut redaction);

    redaction
}

/// The content pass of [`sanitize_observation_with_evidence`]: URL
/// credentials, query strings and fragments are stripped; for a `command`
/// observation, or text that shows a `$ ` command line, shell variable
/// assignments are scrubbed; then secrets are masked. The closing digest
/// (SUMM-002) runs every line's source text through this too.
pub(crate) fn sanitize_observation_content(content: &str, kind: ObservationKind) -> String {
    let sanitize_cmd =
        kind == ObservationKind::Command || content.starts_with("$ ") || content.contains("\n\n$ ");
    let url_clean = sanitize_urls_in_text(content);
    let cmd_clean = if sanitize_cmd {
        sanitize_command_assignments(&url_clean)
    } else {
        url_clean
    };
    mask_secrets(&cmd_clean)
}

fn merge_evidence(target: &mut RedactionEvidence, other: RedactionEvidence) {
    target.count += other.count;
    for class in other.classes {
        if !target.classes.contains(&class) {
            target.classes.push(class);
        }
    }
}

fn sanitize_provenance_map(
    map: &Map<String, Value>,
    redaction: &mut RedactionEvidence,
) -> Map<String, Value> {
    let clean_keys: Vec<String> = map.keys().map(|k| clean_provenance_key(k)).collect();
    let mut names = ProvenanceKeyNames::new(&clean_keys);
    let mut out = Map::with_capacity(map.len());
    for ((key, value), clean_key) in map.iter().zip(clean_keys) {
        let (_, key_ev) = mask_secrets_with_evidence(key);
        merge_evidence(redaction, key_ev);
        let clean_key = names.claim(clean_key, &out);

        if key == "command" || key == "cmd" {
            match value {
                Value::String(s) => {
                    let (_, ev) = mask_secrets_with_evidence(s);
                    merge_evidence(redaction, ev);
                    if let Some(cmd_name) = extract_command_name(Some(s)) {
                        out.insert(clean_key, Value::String(mask_secrets(&cmd_name)));
                    }
                }
                other => {
                    out.insert(clean_key, sanitize_provenance_value(other, redaction));
                }
            }
            continue;
        }

        if key == "url" {
            match value {
                Value::String(s) => {
                    let (_, ev) = mask_secrets_with_evidence(s);
                    merge_evidence(redaction, ev);
                    let cleaned = sanitize_url(s);
                    if !cleaned.is_empty() {
                        out.insert(clean_key, Value::String(cleaned));
                    }
                }
                other => {
                    out.insert(clean_key, sanitize_provenance_value(other, redaction));
                }
            }
            continue;
        }

        if is_sensitive_provenance_key(key) {
            if let Value::String(s) = value {
                let (_, ev) = mask_secrets_with_evidence(&format!("token={s}"));
                merge_evidence(redaction, ev);
            }
            out.insert(clean_key, Value::String("[REDACTED]".to_string()));
            continue;
        }

        out.insert(clean_key, sanitize_provenance_value(value, redaction));
    }
    out
}

/// The persisted form of a provenance key: URLs, command assignments, and
/// secrets masked, as for any other provenance text.
fn clean_provenance_key(key: &str) -> String {
    mask_secrets(&sanitize_command_assignments(&sanitize_urls_in_text(key)))
}

/// Gives each sanitized provenance key in one map a distinct name (GH-402).
///
/// Distinct original keys can mask to the same text, such as two token-shaped
/// keys that both become `[REDACTED]`. Inserting both would silently replace
/// one value with the other. Instead the first key in input order keeps the
/// sanitized name and each later one gets the first free `~N` suffix (from
/// `~2`), skipping names already written and names another key sanitizes to.
/// The suffix is derived from the masked text alone, so it never exposes the
/// original key.
struct ProvenanceKeyNames {
    /// Every key's sanitized form, so a suffix never takes a name a later key
    /// would otherwise keep.
    reserved: HashSet<String>,
    /// The next suffix to try per sanitized name. A candidate passed over is
    /// in `out` or `reserved`, and neither ever shrinks, so it can never
    /// become free again; resuming here keeps the work linear in the number
    /// of keys, however many collide.
    next_suffix: HashMap<String, usize>,
}

impl ProvenanceKeyNames {
    fn new(clean_keys: &[String]) -> Self {
        Self {
            reserved: clean_keys.iter().cloned().collect(),
            next_suffix: HashMap::new(),
        }
    }

    /// The name to store `clean_key` under, given the entries already in
    /// `out`.
    fn claim(&mut self, clean_key: String, out: &Map<String, Value>) -> String {
        if !out.contains_key(&clean_key) {
            return clean_key;
        }
        let next = self.next_suffix.entry(clean_key.clone()).or_insert(2);
        loop {
            let candidate = format!("{clean_key}~{next}");
            *next += 1;
            if !out.contains_key(&candidate) && !self.reserved.contains(&candidate) {
                return candidate;
            }
        }
    }
}

fn sanitize_provenance_value(value: &Value, redaction: &mut RedactionEvidence) -> Value {
    match value {
        Value::String(s) => Value::String(sanitize_string_with_evidence(s, redaction)),
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|item| sanitize_provenance_value(item, redaction))
                .collect(),
        ),
        Value::Object(nested) => Value::Object(sanitize_provenance_map(nested, redaction)),
        Value::Null | Value::Bool(_) | Value::Number(_) => value.clone(),
    }
}

fn sanitize_scope_ids(scope: &ScopeIds, redaction: &mut RedactionEvidence) -> ScopeIds {
    ScopeIds {
        session_id: scope
            .session_id
            .as_deref()
            .map(|s| sanitize_string_with_evidence(s, redaction)),
        repo_id: scope
            .repo_id
            .as_deref()
            .map(|s| sanitize_string_with_evidence(s, redaction)),
        agent_id: scope
            .agent_id
            .as_deref()
            .map(|s| sanitize_string_with_evidence(s, redaction)),
        user_id: scope
            .user_id
            .as_deref()
            .map(|s| sanitize_string_with_evidence(s, redaction)),
        task_id: scope
            .task_id
            .as_deref()
            .map(|s| sanitize_string_with_evidence(s, redaction)),
    }
}

fn sanitize_string_with_evidence(s: &str, redaction: &mut RedactionEvidence) -> String {
    let (_, ev) = mask_secrets_with_evidence(s);
    merge_evidence(redaction, ev);
    let url_clean = sanitize_urls_in_text(s);
    let assigned = sanitize_command_assignments(&url_clean);
    mask_secrets(&assigned)
}

fn is_sensitive_provenance_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    if lower == "inputkeys" {
        return false;
    }
    matches!(
        lower.as_str(),
        "api_key"
            | "apikey"
            | "api-key"
            | "token"
            | "access_token"
            | "refresh_token"
            | "auth_token"
            | "secret"
            | "client_secret"
            | "api_secret"
            | "secret_key"
            | "private_key"
            | "access_key"
            | "password"
            | "passwd"
            | "pwd"
            | "authorization"
            | "auth"
            | "credential"
            | "credentials"
    ) || lower.contains("password")
        || lower.contains("passwd")
        || lower.contains("secret")
        || lower.contains("token")
        || lower.contains("apikey")
        || lower.contains("api_key")
        || lower.contains("api-key")
        || lower.contains("credential")
}

/// Strip userinfo (`user:pass@`), query strings (`?...`), and fragments
/// (`#...`) from a URL string, then mask any secrets remaining in the host or
/// path.
pub fn sanitize_url(url: &str) -> String {
    let stripped = strip_url_sensitive_parts(url);
    mask_secrets(&stripped)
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

fn sanitize_urls_in_text(text: &str) -> String {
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
        Regex::new(
            r#"(?:^|(?P<pre>[\s;|&(]))(?P<name>[A-Za-z_][A-Za-z0-9_]*)=(?:"(?:\\[\s\S]|[^"\\])*"|'[^']*'|\\[\s\S]|[^\s'"\\;|&)])+"#,
        )
        .expect("command assignment regex compiles")
    })
}

fn sanitize_command_assignments(text: &str) -> String {
    if !text.contains('=') {
        return text.to_string();
    }
    command_assignment_regex()
        .replace_all(text, "${pre}${name}=[REDACTED]")
        .into_owned()
}

/// Extract the executable/command name from a shell command string, skipping
/// leading environment variable assignments (`VAR=value`), command separators
/// (`;`, `&&`, `||`, `|`, `&`), and `env` wrappers with their options and
/// option operands (see [`skip_env_arguments`]). Returns `None` when the
/// command consists solely of variable assignments, when the remaining token
/// itself carries a secret or assignment, or when an `env` wrapper's options
/// leave the executable ambiguous.
///
/// This mirrors `extract_command_name` in the `kindling` crate's hook filter;
/// that crate's `service_extractor_agrees_with_hook` test pins the two (#653).
fn extract_command_name(command: Option<&str>) -> Option<String> {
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

#[cfg(test)]
mod tests {
    use super::*;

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
    }

    #[test]
    fn shell_assignment_masking_keeps_command_boundaries() {
        for input in [
            r"SETTING=one\|two; echo done",
            "SETTING=\"one\\\ntwo\"; echo done",
        ] {
            assert_eq!(
                sanitize_command_assignments(input),
                "SETTING=[REDACTED]; echo done"
            );
        }
    }

    /// `env` options that take an operand must consume it, so the operand is
    /// never recorded as the executable (#653, the service twin of #541).
    /// The full #541 table runs against both extractors in the `kindling`
    /// crate's `service_extractor_agrees_with_hook` test.
    #[test]
    fn env_wrapper_skips_option_operands_or_declines() {
        let cases: &[(&str, Option<&str>)] = &[
            ("env", Some("env")),
            ("env ls", Some("ls")),
            ("env -i FOO=1 ls", Some("ls")),
            ("env FOO=1", None),
            ("env -u FOO ls", Some("ls")),
            ("env -C /tmp ls", Some("ls")),
            ("env -P /usr/bin ls", Some("ls")),
            ("env -iuFOO ls", Some("ls")),
            ("env --unset=FOO ls", Some("ls")),
            ("env --chdir /tmp ls", Some("ls")),
            ("env -a name ls", Some("ls")),
            ("env -u FOO -- ls", Some("ls")),
            ("env -u FOO env -C /tmp ls", Some("ls")),
            ("env -S 'ls -l'", None),
            ("env --split-string='ls -l'", None),
            ("env -u", None),
            ("env -u ; ls", None),
            ("env -C /tmp && make", None),
            ("env -x FOO ls", None),
            ("env --uns FOO ls", None),
            ("env FOO=1 -u BAR ls", None),
            ("env --help", None),
        ];
        for (command, expected) in cases {
            assert_eq!(
                extract_command_name(Some(command)).as_deref(),
                *expected,
                "command: {command}"
            );
        }
    }
}
