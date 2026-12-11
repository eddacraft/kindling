//! The capture hooks' spool (#346).
//!
//! When a capture hook (`post-tool-use`, `post-tool-use-failure`,
//! `user-prompt-submit`, `subagent-stop`) cannot reach the daemon, its
//! observation is written to a per-project spool file instead of being
//! dropped, and the next capture hook that reaches the daemon replays it. The
//! spool is [`kindling_client::spool::SpooledClient`] with:
//!
//! - a path under `<kindling home>/projects/<project id>/`, next to the
//!   project's default database (independent of `KINDLING_DB_PATH`): the
//!   historic `hook-spool.ndjson` for the default daemon destination, or a
//!   destination-qualified `hook-spool-<destination id>.ndjson` for a
//!   non-default socket or TCP port;
//! - the cross-process lock, since every hook is its own process and parallel
//!   tool calls run their hooks at once;
//! - a drain budget of [`SPOOL_DRAIN_BUDGET`], so replaying a backlog fits in
//!   Claude Code's 5 s capture-hook timeout together with the capsule lookup
//!   and one request;
//! - an 8 MiB / 7-day retention cap;
//! - [`mask_for_spool`] as the entry sanitizer, so a spooled entry is masked
//!   as the daemon would mask it before it reaches the disk.
//!
//! With a healthy daemon and an empty spool nothing is written: no spool,
//! lock or status file is created.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use kindling_client::spool::SpoolConfig;
use kindling_client::{default_port_path, default_socket_path, ClientConfig, Transport};
use kindling_service::filter::sanitize_observation_with_evidence;
use kindling_types::{Observation, ObservationInput};

/// File name of the hook spool in the project's directory.
pub(crate) const HOOK_SPOOL_FILE: &str = "hook-spool.ndjson";

/// Time a capture hook spends replaying a backlog before it sends (or
/// spools) its own event, so the event itself still has time for a request.
/// The hook's [`CAPTURE_DEADLINE`](super::CAPTURE_DEADLINE) shortens it
/// further when less time is left, and cuts off the request in flight.
pub(crate) const SPOOL_DRAIN_BUDGET: Duration = Duration::from_millis(1_500);

/// Retention: the oldest entries are dropped past 8 MiB.
const SPOOL_MAX_BYTES: u64 = 8 * 1024 * 1024;
/// Retention: entries older than 7 days are dropped.
const SPOOL_MAX_AGE_MS: i64 = 7 * 24 * 60 * 60 * 1000;

/// Resolve a daemon endpoint path to an absolute path so the destination key
/// is stable across hooks run from different working directories. A relative
/// `KINDLING_SOCK` (or port path) is resolved against the process cwd — the
/// directory the client connects from — so two hooks in different
/// subdirectories of the same project that resolve the same relative path to
/// different sockets no longer share a destination key and spool. The endpoint
/// need not exist, so this never canonicalises through the filesystem.
fn absolute_endpoint(path: &Path) -> PathBuf {
    if path.is_absolute() {
        return path.to_path_buf();
    }
    std::env::current_dir()
        .map(|cwd| cwd.join(path))
        .unwrap_or_else(|_| path.to_path_buf())
}

/// The capture spool for a concrete daemon destination.
///
/// The historical default rendezvous keeps its stable filename so an upgrade
/// replays its existing backlog. A non-default socket or TCP port gets a
/// destination-qualified filename instead, preventing a backlog captured for
/// one configured daemon from being replayed to another after configuration
/// changes. Legacy custom-destination spools are deliberately left untouched:
/// replaying an unbound backlog would be unsafe.
pub(crate) fn hook_spool_path_for_client(client: &ClientConfig) -> Option<PathBuf> {
    kindling_store::default_kindling_home().map(|home| {
        let destination = match client.transport {
            #[cfg(unix)]
            Transport::Uds => format!("uds:{}", absolute_endpoint(&client.socket_path).display()),
            Transport::Tcp => format!("tcp:{}", absolute_endpoint(&client.port_path).display()),
        };
        let default_destination = match client.transport {
            #[cfg(unix)]
            Transport::Uds => default_socket_path().map(|path| format!("uds:{}", path.display())),
            Transport::Tcp => default_port_path().map(|path| format!("tcp:{}", path.display())),
        };
        hook_spool_path_for_destination_in(
            &home,
            &client.project_root,
            &destination,
            default_destination.as_deref() == Some(destination.as_str()),
        )
    })
}

/// `<kindling_home>/projects/<project id>/hook-spool.ndjson`.
pub(crate) fn hook_spool_path_in(kindling_home: &Path, project_root: &str) -> PathBuf {
    kindling_home
        .join("projects")
        .join(kindling_store::project_id(project_root))
        .join(HOOK_SPOOL_FILE)
}

fn hook_spool_path_for_destination_in(
    kindling_home: &Path,
    project_root: &str,
    destination: &str,
    is_default_destination: bool,
) -> PathBuf {
    if is_default_destination {
        return hook_spool_path_in(kindling_home, project_root);
    }
    let destination_id = kindling_store::project_id(destination);
    kindling_home
        .join("projects")
        .join(kindling_store::project_id(project_root))
        .join(format!("hook-spool-{destination_id}.ndjson"))
}

/// The capture hooks' spool configuration (see the module docs).
pub(crate) fn hook_spool_config(spool_path: PathBuf) -> SpoolConfig {
    SpoolConfig::new(spool_path)
        .with_process_lock(true)
        .with_drain_budget(SPOOL_DRAIN_BUDGET)
        .with_max_bytes(SPOOL_MAX_BYTES)
        .with_max_age_ms(SPOOL_MAX_AGE_MS)
        .with_entry_sanitizer(Arc::new(mask_for_spool))
}

/// Mask an observation the way the daemon masks it on receipt
/// (`sanitize_observation_with_evidence` over content, provenance and scope),
/// so a spooled entry at rest holds no more than the database would.
///
/// Only the spool path runs this. The daemon masks the entry again when it is
/// replayed. That second pass never reveals anything this one hid, and for
/// the hooks' own output it changes nothing (see the tests), but masking is
/// not idempotent for every input: a second pass can mask more.
pub(crate) fn mask_for_spool(input: &mut ObservationInput) {
    let mut observation = Observation {
        id: input.id.clone().unwrap_or_default(),
        kind: input.kind,
        content: std::mem::take(&mut input.content),
        provenance: input.provenance.clone().unwrap_or_default(),
        ts: input.ts.unwrap_or_default(),
        scope_ids: std::mem::take(&mut input.scope_ids),
        redacted: input.redacted.unwrap_or(false),
    };
    sanitize_observation_with_evidence(&mut observation);
    input.content = observation.content;
    input.scope_ids = observation.scope_ids;
    if input.provenance.is_some() {
        input.provenance = Some(observation.provenance);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hook::{map_capture_in_project, HookInput, HookType};
    use serde_json::json;

    const ROOT: &str = "/tmp/kindling-capture-spool/repo";

    fn masked(input: &ObservationInput) -> ObservationInput {
        let mut out = input.clone();
        mask_for_spool(&mut out);
        out
    }

    fn hook(value: serde_json::Value) -> HookInput {
        serde_json::from_value(value).expect("hook input")
    }

    /// Secrets built at run time, so no token-shaped literal is in the source.
    fn fake_secrets() -> Vec<String> {
        vec![
            format!("ghp_{}", "a".repeat(36)),
            format!("sk-{}", "b".repeat(48)),
            format!("AKIA{}", "C".repeat(16)),
            format!("Bearer {}", "d".repeat(32)),
            format!("Basic {}==", "e".repeat(24)),
            format!("password={}", "f".repeat(12)),
            format!("API_TOKEN={}", "g".repeat(20)),
            format!(
                "https://user:{}@example.com/x?token={}",
                "h".repeat(10),
                "i".repeat(10)
            ),
        ]
    }

    /// Realistic capture inputs: every capture hook, carrying fake secrets in
    /// the places a real event would.
    fn fixtures() -> Vec<ObservationInput> {
        let mut out = Vec::new();
        for secret in fake_secrets() {
            let events = [
                (
                    HookType::PostToolUse,
                    json!({
                        "session_id": "s1", "cwd": ROOT, "tool_use_id": "toolu_1",
                        "tool_name": "Bash",
                        "tool_input": { "command": format!("curl -H '{secret}' https://api") },
                        "tool_response": { "stdout": format!("echo {secret}"), "stderr": "" }
                    }),
                ),
                (
                    HookType::PostToolUseFailure,
                    json!({
                        "session_id": "s1", "cwd": ROOT, "tool_name": "WebFetch",
                        "tool_input": { "url": format!("https://example.com/?key={secret}") },
                        "error": format!("failed with {secret}")
                    }),
                ),
                (
                    HookType::PostToolUse,
                    json!({
                        "session_id": "s1", "cwd": ROOT, "tool_name": "Edit",
                        "tool_input": {
                            "file_path": "/x/.env",
                            "old_string": "A=1",
                            "new_string": format!("{secret}\n")
                        }
                    }),
                ),
                (
                    HookType::UserPromptSubmit,
                    json!({ "session_id": "s1", "cwd": ROOT, "prompt": format!("use {secret} please") }),
                ),
                (
                    HookType::SubagentStop,
                    json!({
                        "session_id": "s1", "cwd": ROOT, "agent_type": "Explore",
                        "agent_id": "a1", "last_assistant_message": format!("found {secret}")
                    }),
                ),
            ];
            for (hook_type, payload) in events {
                if let Some(obs) = map_capture_in_project(hook_type, &hook(payload), ROOT) {
                    out.push(obs);
                }
            }
        }
        out
    }

    #[test]
    fn realistic_hook_fixtures_are_idempotent_under_double_masking() {
        let fixtures = fixtures();
        assert!(fixtures.len() >= 30, "{} fixtures", fixtures.len());
        for input in fixtures {
            let once = masked(&input);
            assert_eq!(masked(&once), once, "f(f(x)) != f(x) for {input:?}");
        }
    }

    #[test]
    fn masked_fixtures_hold_none_of_the_fake_secrets() {
        let secrets = fake_secrets();
        for input in fixtures() {
            let text = serde_json::to_string(&masked(&input)).unwrap();
            for secret in &secrets {
                // The credential part of each fake secret: its last run of
                // alphanumerics (what follows the scheme or separator).
                let core = secret
                    .split(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '-')
                    .rfind(|part| !part.is_empty())
                    .unwrap();
                assert!(!text.contains(core), "{core:?} survived in {text}");
            }
        }
    }

    #[test]
    fn masking_keeps_id_kind_ts_and_absent_provenance() {
        let mut input = map_capture_in_project(
            HookType::UserPromptSubmit,
            &hook(json!({ "session_id": "s1", "cwd": ROOT, "prompt": "plain" })),
            ROOT,
        )
        .unwrap();
        input.id = Some("id-1".to_string());
        input.ts = Some(1_234);
        let out = masked(&input);
        assert_eq!(out, input, "nothing to mask: unchanged");

        input.provenance = None;
        assert_eq!(masked(&input).provenance, None);
    }

    /// Masking a provenance or scope value is a case the hook's own filter
    /// does not cover: the spool still masks it.
    #[test]
    fn masks_scope_and_provenance_like_the_daemon() {
        let secret = format!("ghp_{}", "z".repeat(36));
        let mut input = map_capture_in_project(
            HookType::UserPromptSubmit,
            &hook(json!({ "session_id": "s1", "cwd": ROOT, "prompt": "hi" })),
            ROOT,
        )
        .unwrap();
        input.scope_ids.agent_id = Some(secret.clone());
        input
            .provenance
            .as_mut()
            .unwrap()
            .insert("note".to_string(), json!(format!("token {secret}")));
        let text = serde_json::to_string(&masked(&input)).unwrap();
        assert!(!text.contains(&secret), "{text}");
        assert!(text.contains("[REDACTED]"), "{text}");
    }

    /// A small deterministic generator (xorshift), so the property test needs
    /// no extra dependency and is reproducible.
    struct Gen(u64);

    impl Gen {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        fn pick<'a>(&mut self, items: &'a [String]) -> &'a str {
            &items[(self.next() % items.len() as u64) as usize]
        }
    }

    /// Fragments that sit on the edges of the masking rules: prefixes,
    /// separators, redaction markers, URL and command shapes.
    fn fragments() -> Vec<String> {
        let mut parts: Vec<String> = [
            "ghp_",
            "sk-",
            "sk-ant-",
            "AKIA",
            "Bearer ",
            "Basic ",
            "token",
            "password",
            "api_key",
            "secret",
            "=",
            ":",
            " ",
            "\n",
            "\n\n$ ",
            "$ ",
            "'",
            "\"",
            "==",
            "//",
            "https://",
            "@",
            "?",
            "&",
            "#",
            "[REDACTED]",
            "=[REDACTED]",
            "export ",
            "-H ",
            "KEY=",
            "x",
            "-",
            "_",
            "/",
            ".",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        // A PEM header, split so the source holds no key-shaped literal.
        parts.push(["-----BEGIN RSA PRIV", "ATE KEY-----"].concat());
        for n in [4, 8, 12, 20, 36, 40] {
            parts.push("a".repeat(n));
            parts.push("Z9".repeat(n / 2));
        }
        parts
    }

    /// Everything in `twice` outside a redaction marker already appears in
    /// `once`: the second pass only replaces or removes text, never brings
    /// back text the first pass hid.
    ///
    /// A mask writes `<key>=[REDACTED]` whatever separator the key had (a
    /// second pass can turn `password:[REDACTED]` into `password=[REDACTED]`),
    /// so the `=` just before a marker is the mask's own and is not checked.
    fn reveals_nothing(once: &str, twice: &str) -> bool {
        let pieces: Vec<&str> = twice.split("[REDACTED]").collect();
        let last = pieces.len() - 1;
        pieces.iter().enumerate().all(|(i, piece)| {
            let piece = if i < last {
                piece.strip_suffix('=').unwrap_or(piece)
            } else {
                piece
            };
            piece.is_empty() || once.contains(piece)
        })
    }

    #[test]
    fn a_second_pass_never_reveals_what_the_first_hid() {
        let parts = fragments();
        let mut gen = Gen(0x9e37_79b9_7f4a_7c15);
        let mut changed = 0usize;
        for case in 0..20_000 {
            let len = 1 + (gen.next() % 12) as usize;
            let text: String = (0..len).map(|_| gen.pick(&parts)).collect();
            let kind = if case % 2 == 0 {
                kindling_types::ObservationKind::Command
            } else {
                kindling_types::ObservationKind::Message
            };
            let input = ObservationInput {
                id: Some(format!("id-{case}")),
                kind,
                content: text.clone(),
                provenance: Some(serde_json::Map::from_iter([(
                    "note".to_string(),
                    json!(text.clone()),
                )])),
                ts: Some(1),
                scope_ids: kindling_types::ScopeIds {
                    session_id: Some(text.clone()),
                    ..Default::default()
                },
                redacted: None,
            };
            let once = masked(&input);
            let twice = masked(&once);
            if twice != once {
                changed += 1;
            }
            assert!(
                reveals_nothing(&once.content, &twice.content),
                "content: {:?} -> {:?} -> {:?}",
                input.content,
                once.content,
                twice.content
            );
            let (s1, s2) = (
                once.scope_ids.session_id.as_deref().unwrap(),
                twice.scope_ids.session_id.as_deref().unwrap(),
            );
            // Name the case, not the values: the seeded generator reproduces
            // it, and scope values are not printed from a masking test.
            assert!(
                reveals_nothing(s1, s2),
                "session id: a second pass revealed text in generated case {case}"
            );
            let (p1, p2) = (
                once.provenance.as_ref().unwrap()["note"]
                    .as_str()
                    .unwrap_or(""),
                twice.provenance.as_ref().unwrap()["note"]
                    .as_str()
                    .unwrap_or(""),
            );
            assert!(reveals_nothing(p1, p2), "provenance: {p1:?} -> {p2:?}");
        }
        // Not asserted: masking is not idempotent for every input, and this
        // corpus may or may not hit such a case. Printed for the record.
        eprintln!("second pass changed {changed} of 20000 generated inputs");
    }

    #[test]
    fn non_default_destinations_never_share_a_capture_spool() {
        let home = Path::new("/tmp/kindling-capture-spool-home");
        let default = hook_spool_path_for_destination_in(
            home,
            ROOT,
            "uds:/home/u/.kindling/kindling.sock",
            true,
        );
        let first =
            hook_spool_path_for_destination_in(home, ROOT, "uds:/run/kindling/first.sock", false);
        let second =
            hook_spool_path_for_destination_in(home, ROOT, "uds:/run/kindling/second.sock", false);
        assert_eq!(default, hook_spool_path_in(home, ROOT));
        assert_ne!(first, default);
        assert_ne!(first, second);
    }

    #[test]
    fn relative_endpoints_are_resolved_against_the_cwd() {
        let abs = Path::new("/run/kindling/first.sock");
        assert_eq!(absolute_endpoint(abs), abs);

        let rel = Path::new("relative.sock");
        let expected = std::env::current_dir().unwrap().join(rel);
        assert_eq!(absolute_endpoint(rel), expected);
    }

    #[test]
    fn spool_path_is_per_project_under_the_kindling_home() {
        let home = Path::new("/home/u/.kindling");
        let path = hook_spool_path_in(home, ROOT);
        assert_eq!(
            path,
            home.join("projects")
                .join(kindling_store::project_id(ROOT))
                .join("hook-spool.ndjson")
        );
        assert_ne!(path, hook_spool_path_in(home, "/tmp/other"));
    }
}
