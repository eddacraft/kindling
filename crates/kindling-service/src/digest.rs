//! Closing digest (SUMM-002): a fixed-format, model-free summary built from a
//! capsule's own observations when it closes with `generate_summary` set and
//! no summary content.
//!
//! The digest is a pure function of the observations it is given: the same
//! observations, in the same order, always produce byte-identical text and the
//! same evidence list. It lists, in this order and each only when non-empty:
//!
//! 1. **Files touched**: distinct paths of `file_diff` observations, most
//!    recently touched last, at most [`MAX_FILES`].
//! 2. **Failed commands**: `command` observations with a non-zero `exitCode`
//!    or `hasError` in provenance, at most [`MAX_FAILED_COMMANDS`].
//! 3. **Errors**: `error` and `node_error` observations, and other tool
//!    observations with `hasError`, at most [`MAX_ERRORS`].
//! 4. **Recent prompts**: `message` observations with provenance
//!    `role: "user"`, at most [`MAX_PROMPTS`].
//! 5. **Subagent results**: `node_end` observations, at most
//!    [`MAX_SUBAGENT_RESULTS`].
//!
//! Each section keeps its most recent entries, listed oldest first. Every
//! source text goes through the service boundary's content cleanup
//! ([`sanitize_observation_content`]: URL credentials, query strings and
//! fragments stripped, shell variable assignments scrubbed in commands,
//! secrets masked), so an observation that reached the store without it (an
//! import, a direct store write) is cleaned too. Each line is then
//! whitespace-collapsed, cleaned again and only then cut to a per-line limit,
//! so a cut never leaves half a secret behind. The whole digest stays within
//! [`MAX_DIGEST_CHARS`]: sections fill the budget in order, and a section that
//! does not fit keeps its newest lines and drops its oldest. `evidence_refs`
//! names exactly the observations whose lines were written. Redacted
//! observations are skipped.

use kindling_types::{Id, Observation, ObservationKind};
use serde_json::Value;

use crate::filter::sanitize_observation_content;

/// Confidence recorded on a digest: a fixed value that marks derived text.
pub const DIGEST_CONFIDENCE: f64 = 0.5;

/// How many of the capsule's most recent observations the digest reads.
pub const DIGEST_SCAN_LIMIT: u32 = 1_000;

/// Upper bound on the digest length, in characters.
pub const MAX_DIGEST_CHARS: usize = 4_000;

/// Section caps.
pub const MAX_FILES: usize = 20;
pub const MAX_FAILED_COMMANDS: usize = 5;
pub const MAX_ERRORS: usize = 5;
pub const MAX_PROMPTS: usize = 5;
pub const MAX_SUBAGENT_RESULTS: usize = 3;

/// Per-line limits, in characters (an ellipsis marks a cut line).
const SHORT_LINE_CHARS: usize = 200;
const LONG_LINE_CHARS: usize = 300;

const HEADER: &str =
    "Session digest (built by kindling from this capsule's observations; not model-written)";

/// A built digest: its text and the observation ids its lines were taken
/// from, in line order.
#[derive(Debug, Clone, PartialEq)]
pub struct Digest {
    pub content: String,
    pub evidence_refs: Vec<Id>,
}

struct Line<'a> {
    text: String,
    source: &'a Id,
}

/// Build the digest from `observations`, given in capsule order (oldest
/// first). Returns `None` when no section has an entry, so nothing is stored.
pub fn build_digest(observations: &[Observation]) -> Option<Digest> {
    let cleaned: Vec<Observation> = observations
        .iter()
        .filter(|o| !o.redacted)
        .map(|o| Observation {
            content: sanitize_observation_content(&o.content, o.kind),
            ..o.clone()
        })
        .collect();
    let live: Vec<&Observation> = cleaned.iter().collect();

    let sections: [(&str, Vec<Line<'_>>); 5] = [
        ("Files touched", files_touched(&live)),
        ("Failed commands", failed_commands(&live)),
        ("Errors", errors(&live)),
        ("Recent prompts", recent_prompts(&live)),
        ("Subagent results", subagent_results(&live)),
    ];

    let mut content = String::from(HEADER);
    let mut evidence_refs: Vec<Id> = Vec::new();
    let mut any = false;
    let mut used = content.chars().count();
    for (title, lines) in sections {
        // Fill the remaining budget from the newest line backwards, so a cut
        // drops the section's oldest lines; then write them oldest first.
        let heading = format!("\n\n{title}:");
        let mut cost = heading.chars().count();
        let mut keep = 0;
        for line in lines.iter().rev() {
            let next = cost + 3 + line.text.chars().count(); // "\n- " + text
            if used + next > MAX_DIGEST_CHARS {
                break;
            }
            cost = next;
            keep += 1;
        }
        if keep == 0 {
            continue;
        }
        content.push_str(&heading);
        for line in &lines[lines.len() - keep..] {
            content.push_str("\n- ");
            content.push_str(&line.text);
            if !evidence_refs.contains(line.source) {
                evidence_refs.push(line.source.clone());
            }
        }
        used += cost;
        any = true;
    }

    any.then_some(Digest {
        content,
        evidence_refs,
    })
}

fn files_touched<'a>(live: &[&'a Observation]) -> Vec<Line<'a>> {
    // Latest touch per path, kept in order of that touch.
    let mut latest: Vec<(String, &'a Id)> = Vec::new();
    for obs in live.iter().filter(|o| o.kind == ObservationKind::FileDiff) {
        let Some(path) = file_path(obs) else {
            continue;
        };
        latest.retain(|(p, _)| *p != path);
        latest.push((path, &obs.id));
    }
    last_n(latest, MAX_FILES)
        .into_iter()
        .map(|(path, source)| Line {
            text: clean(&path, ObservationKind::FileDiff, SHORT_LINE_CHARS),
            source,
        })
        .collect()
}

fn failed_commands<'a>(live: &[&'a Observation]) -> Vec<Line<'a>> {
    let lines = live
        .iter()
        .filter(|o| o.kind == ObservationKind::Command)
        .filter_map(|obs| {
            let exit = obs.provenance.get("exitCode").and_then(Value::as_i64);
            let failed = exit.is_some_and(|code| code != 0) || has_error(obs);
            if !failed {
                return None;
            }
            let command = obs
                .content
                .lines()
                .find(|l| l.starts_with("$ "))
                .unwrap_or_else(|| first_line(&obs.content));
            let text = match exit {
                Some(code) if code != 0 => format!("{command} (exit {code})"),
                _ => command.to_string(),
            };
            Some(Line {
                text: clean(&text, ObservationKind::Command, SHORT_LINE_CHARS),
                source: &obs.id,
            })
        })
        .collect();
    last_n(lines, MAX_FAILED_COMMANDS)
}

fn errors<'a>(live: &[&'a Observation]) -> Vec<Line<'a>> {
    let lines = live
        .iter()
        .filter_map(|obs| {
            let text = match obs.kind {
                ObservationKind::Error | ObservationKind::NodeError => obs.content.clone(),
                // Failed commands have their own section.
                ObservationKind::Command => return None,
                _ if has_error(obs) => {
                    let detail = obs
                        .content
                        .rfind("Error: ")
                        .map(|at| &obs.content[at..])
                        .unwrap_or(&obs.content);
                    match obs.provenance.get("toolName").and_then(Value::as_str) {
                        Some(tool) => format!("{tool}: {detail}"),
                        None => detail.to_string(),
                    }
                }
                _ => return None,
            };
            Some(Line {
                text: clean(&text, obs.kind, SHORT_LINE_CHARS),
                source: &obs.id,
            })
        })
        .collect();
    last_n(lines, MAX_ERRORS)
}

fn recent_prompts<'a>(live: &[&'a Observation]) -> Vec<Line<'a>> {
    let lines = live
        .iter()
        .filter(|o| {
            o.kind == ObservationKind::Message
                && o.provenance.get("role").and_then(Value::as_str) == Some("user")
        })
        .map(|obs| Line {
            text: clean(&obs.content, ObservationKind::Message, LONG_LINE_CHARS),
            source: &obs.id,
        })
        .collect();
    last_n(lines, MAX_PROMPTS)
}

fn subagent_results<'a>(live: &[&'a Observation]) -> Vec<Line<'a>> {
    let lines = live
        .iter()
        .filter(|o| o.kind == ObservationKind::NodeEnd)
        .map(|obs| Line {
            text: clean(&obs.content, ObservationKind::NodeEnd, LONG_LINE_CHARS),
            source: &obs.id,
        })
        .collect();
    last_n(lines, MAX_SUBAGENT_RESULTS)
}

/// The path a `file_diff` touched: provenance `filePath`, else the content's
/// `File: ` line.
fn file_path(obs: &Observation) -> Option<String> {
    obs.provenance
        .get("filePath")
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| {
            obs.content
                .lines()
                .find_map(|l| l.strip_prefix("File: "))
                .map(str::to_string)
        })
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty())
}

fn has_error(obs: &Observation) -> bool {
    obs.provenance.get("hasError").and_then(Value::as_bool) == Some(true)
}

fn first_line(content: &str) -> &str {
    content
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or(content)
}

/// The last `n` items, in their original order.
fn last_n<T>(mut items: Vec<T>, n: usize) -> Vec<T> {
    let skip = items.len().saturating_sub(n);
    items.drain(..skip);
    items
}

/// Collapse whitespace, apply the boundary content cleanup (as `kind`), then
/// cut to `max_chars` characters.
fn clean(text: &str, kind: ObservationKind, max_chars: usize) -> String {
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let masked = sanitize_observation_content(&collapsed, kind);
    if masked.chars().count() <= max_chars {
        return masked;
    }
    let mut cut: String = masked.chars().take(max_chars - 1).collect();
    cut.push('…');
    cut
}

#[cfg(test)]
mod tests {
    use super::*;
    use kindling_types::ScopeIds;
    use serde_json::{json, Map};

    fn obs(id: &str, kind: ObservationKind, content: &str, prov: Value) -> Observation {
        let provenance: Map<String, Value> = prov.as_object().cloned().unwrap_or_default();
        Observation {
            id: id.to_string(),
            kind,
            content: content.to_string(),
            provenance,
            ts: 0,
            scope_ids: ScopeIds::default(),
            redacted: false,
        }
    }

    fn session() -> Vec<Observation> {
        vec![
            obs(
                "p1",
                ObservationKind::Message,
                "fix the   failing\ntest",
                json!({"role": "user"}),
            ),
            obs(
                "f1",
                ObservationKind::FileDiff,
                "Tool: Edit\n\nFile: src/a.rs\n\nAction: Edited file",
                json!({"toolName": "Edit", "filePath": "src/a.rs", "hasError": false}),
            ),
            obs(
                "c1",
                ObservationKind::Command,
                "Tool: Bash\n\n$ cargo test\n\nerror[E0308]",
                json!({"toolName": "Bash", "exitCode": 101, "hasError": false}),
            ),
            obs(
                "c2",
                ObservationKind::Command,
                "Tool: Bash\n\n$ ls",
                json!({"toolName": "Bash", "exitCode": 0, "hasError": false}),
            ),
            obs(
                "r1",
                ObservationKind::ToolCall,
                "Tool: Read\n\nFile: src/b.rs\n\nError: file not found",
                json!({"toolName": "Read", "filePath": "src/b.rs", "hasError": true}),
            ),
            obs(
                "f2",
                ObservationKind::FileDiff,
                "Tool: Write\n\nFile: src/b.rs\n\nAction: Created/overwrote file",
                json!({"toolName": "Write", "filePath": "src/b.rs", "hasError": false}),
            ),
            obs(
                "f3",
                ObservationKind::FileDiff,
                "Tool: Edit\n\nFile: src/a.rs\n\nAction: Edited file",
                json!({"toolName": "Edit", "filePath": "src/a.rs", "hasError": false}),
            ),
            obs(
                "s1",
                ObservationKind::NodeEnd,
                "Subagent: Explore\n\nOutput:\nfound 3 call sites",
                json!({"agentType": "Explore"}),
            ),
            obs(
                "a1",
                ObservationKind::Message,
                "assistant reply",
                json!({"role": "assistant"}),
            ),
        ]
    }

    #[test]
    fn digest_has_a_fixed_format() {
        let digest = build_digest(&session()).expect("digest");
        assert_eq!(
            digest.content,
            "Session digest (built by kindling from this capsule's observations; not model-written)\n\
             \n\
             Files touched:\n\
             - src/b.rs\n\
             - src/a.rs\n\
             \n\
             Failed commands:\n\
             - $ cargo test (exit 101)\n\
             \n\
             Errors:\n\
             - Read: Error: file not found\n\
             \n\
             Recent prompts:\n\
             - fix the failing test\n\
             \n\
             Subagent results:\n\
             - Subagent: Explore Output: found 3 call sites"
        );
        assert_eq!(digest.evidence_refs, ["f2", "f3", "c1", "r1", "p1", "s1"]);
    }

    #[test]
    fn digest_is_deterministic() {
        let a = build_digest(&session()).expect("digest");
        let b = build_digest(&session()).expect("digest");
        assert_eq!(a, b);
    }

    #[test]
    fn no_entries_means_no_digest() {
        assert_eq!(build_digest(&[]), None);
        let reads_only = vec![
            obs(
                "r1",
                ObservationKind::ToolCall,
                "Tool: Read\n\nFile: x",
                json!({"toolName": "Read", "hasError": false}),
            ),
            obs(
                "a1",
                ObservationKind::Message,
                "hi",
                json!({"role": "assistant"}),
            ),
        ];
        assert_eq!(build_digest(&reads_only), None);
    }

    #[test]
    fn redacted_observations_are_skipped() {
        let mut observations = session();
        for o in observations.iter_mut() {
            o.redacted = o.id != "p1";
        }
        let digest = build_digest(&observations).expect("digest");
        assert_eq!(digest.evidence_refs, ["p1"]);
        assert!(!digest.content.contains("cargo test"));
    }

    #[test]
    fn lines_are_masked_before_they_are_cut() {
        let secret = "sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789ABCDEFGHIJ";
        let prompt = format!("{} use {secret} please", "x".repeat(270));
        let digest = build_digest(&[obs(
            "p1",
            ObservationKind::Message,
            &prompt,
            json!({"role": "user"}),
        )])
        .expect("digest");
        assert!(
            !digest.content.contains("sk-ant-api03"),
            "{}",
            digest.content
        );
        assert!(!digest.content.contains("abcdefghij"), "{}", digest.content);
    }

    #[test]
    fn sections_and_total_length_are_bounded() {
        let mut observations = Vec::new();
        for i in 0..200 {
            observations.push(obs(
                &format!("f{i:03}"),
                ObservationKind::FileDiff,
                "",
                json!({"filePath": format!("src/{}/file{i:03}.rs", "d".repeat(150))}),
            ));
            observations.push(obs(
                &format!("p{i:03}"),
                ObservationKind::Message,
                &format!("prompt{i:03} {}", "word ".repeat(200)),
                json!({"role": "user"}),
            ));
        }
        let digest = build_digest(&observations).expect("digest");
        assert!(digest.content.chars().count() <= MAX_DIGEST_CHARS);
        for line in digest.content.lines().filter(|l| l.starts_with("- ")) {
            assert!(line.chars().count() <= LONG_LINE_CHARS + 2, "{line}");
        }

        // The section caps keep the newest entries: files 180..=199 and at
        // most prompts 195..=199.
        let files: Vec<String> = (180..200).map(|i| format!("f{i:03}")).collect();
        assert_eq!(&digest.evidence_refs[..MAX_FILES], files.as_slice());
        // The character budget then cuts the prompts section from its oldest
        // end, so the newest prompt is kept.
        let prompts = &digest.evidence_refs[MAX_FILES..];
        assert!(
            !prompts.is_empty() && prompts.len() < MAX_PROMPTS,
            "{prompts:?}"
        );
        assert_eq!(prompts.last().map(String::as_str), Some("p199"));
        assert_eq!(digest.evidence_refs.len(), MAX_FILES + prompts.len());

        // evidence_refs names exactly the observations whose lines appear.
        for i in 0..200 {
            for (id, marker) in [
                (format!("f{i:03}"), format!("file{i:03}.rs")),
                (format!("p{i:03}"), format!("prompt{i:03}")),
            ] {
                assert_eq!(
                    digest.evidence_refs.contains(&id),
                    digest.content.contains(&marker),
                    "{id} in evidence iff {marker} in the digest"
                );
            }
        }
    }

    /// Observations stored without the service-boundary cleanup (an import,
    /// a direct store write) are cleaned in the digest: URL credentials and
    /// queries are stripped and command assignments scrubbed, as at the
    /// boundary.
    #[test]
    fn lines_get_the_boundary_url_and_command_cleanup() {
        let digest = build_digest(&[
            obs(
                "c1",
                ObservationKind::Command,
                "Tool: Bash\n\n$ GITHUB_TOKEN=abc123secretvalue cargo publish",
                json!({"toolName": "Bash", "exitCode": 1}),
            ),
            obs(
                "p1",
                ObservationKind::Message,
                "fetch https://alice:hunter2@example.com/repo?key=sekrit please",
                json!({"role": "user"}),
            ),
        ])
        .expect("digest");
        for leaked in ["abc123secretvalue", "alice", "hunter2", "sekrit"] {
            assert!(
                !digest.content.contains(leaked),
                "{leaked} in {}",
                digest.content
            );
        }
        assert!(
            digest
                .content
                .contains("$ GITHUB_TOKEN=[REDACTED] cargo publish (exit 1)"),
            "{}",
            digest.content
        );
        assert!(
            digest.content.contains("example.com/repo"),
            "{}",
            digest.content
        );
    }
}
