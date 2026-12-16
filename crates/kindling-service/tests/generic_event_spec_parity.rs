//! Workspace-only parity checks for the `generic-event@1` contract (#400):
//! - The canonical detector fixture's rules equal, line for line, the
//!   `GenericEventDetector v1 rules` block in the design spec.
//! - The crate-local fixture copies that `generic_event_contract.rs` reads are
//!   byte-identical to the canonical `schema/fixtures/` files.
//!
//! Both checks read files outside this crate (`schema/` and `plans/specs/`), so
//! `Cargo.toml` lists this file in `exclude` and cargo drops the test target
//! from the published package. The tests that ship with the crate live in
//! `generic_event_contract.rs` and read only `tests/fixtures/`.

use std::path::PathBuf;

use serde::Deserialize;

const SPEC: &str = "plans/specs/2026-11-18-generic-event-keyed-append-design.md";
const VENDORED_FIXTURES: [&str; 2] = [
    "generic-event-digest-v1.json",
    "generic-event-detector-v1.json",
];

fn crate_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn repo_root() -> PathBuf {
    crate_dir()
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

#[derive(Deserialize)]
struct DetectorFixtureFile {
    rules: Vec<DetectorFixtureRule>,
}

#[derive(Deserialize)]
struct DetectorFixtureRule {
    name: String,
    pattern: String,
}

/// Extract `(name, pattern)` lines from the ```text block under
/// `### GenericEventDetector v1 rules` in the design spec.
fn parse_spec_detector_block() -> Vec<(String, String)> {
    let spec = std::fs::read_to_string(repo_root().join(SPEC)).expect("read design spec");
    parse_detector_block(&spec)
}

/// Parse the `GenericEventDetector v1 rules` text block from a spec document.
///
/// The fence markers are matched with a literal LF, so a CRLF checkout (which
/// reads back with `\r\n` line endings) would otherwise miss them. Normalize
/// Windows line endings first so both checkouts parse identically.
fn parse_detector_block(spec: &str) -> Vec<(String, String)> {
    let spec = spec.replace("\r\n", "\n");

    let section_start = spec
        .find("### GenericEventDetector v1 rules")
        .expect("spec must contain GenericEventDetector v1 rules section");
    let after_heading = &spec[section_start..];
    let fence_start = after_heading
        .find("```text\n")
        .expect("spec must contain ```text fence")
        + "```text\n".len();
    let after_fence = &after_heading[fence_start..];
    let fence_end = after_fence
        .find("\n```")
        .expect("spec must close ```text fence");
    let block = &after_fence[..fence_end];

    block
        .lines()
        .map(|line| {
            // Strip trailing `# ...` comment (e.g. basicAuth note).
            let without_comment = match line.find("  # ") {
                Some(idx) => line[..idx].trim_end(),
                None => line.trim_end(),
            };
            let mut parts = without_comment.splitn(2, char::is_whitespace);
            let name = parts.next().expect("rule name").to_string();
            let pattern = parts.next().expect("rule pattern").trim_start().to_string();
            (name, pattern)
        })
        .collect()
}

#[test]
fn parse_detector_block_accepts_crlf_checkout() {
    let lf = "### GenericEventDetector v1 rules\n\n```text\nfoo    a+\nbar    b+\n```\n";
    let crlf =
        "### GenericEventDetector v1 rules\r\n\r\n```text\r\nfoo    a+\r\nbar    b+\r\n```\r\n";
    assert_eq!(parse_detector_block(crlf), parse_detector_block(lf));
    assert_eq!(
        parse_detector_block(crlf),
        vec![
            ("foo".to_string(), "a+".to_string()),
            ("bar".to_string(), "b+".to_string()),
        ]
    );

    // The real spec, read as LF and as CRLF, must produce the same rules.
    let lf_spec = std::fs::read_to_string(repo_root().join(SPEC)).expect("read design spec");
    let crlf_spec = lf_spec.replace('\n', "\r\n");
    assert_eq!(
        parse_detector_block(&crlf_spec),
        parse_detector_block(&lf_spec)
    );
}

#[test]
fn detector_fixture_equals_spec_block() {
    let path = repo_root().join("schema/fixtures/generic-event-detector-v1.json");
    let raw = std::fs::read_to_string(&path).expect("read detector fixture");
    let fixture: DetectorFixtureFile = serde_json::from_str(&raw).expect("parse detector fixture");

    let spec_rules = parse_spec_detector_block();
    assert_eq!(
        fixture.rules.len(),
        spec_rules.len(),
        "fixture rule count must match spec block"
    );

    for (idx, ((spec_name, spec_pat), fix_rule)) in
        spec_rules.iter().zip(fixture.rules.iter()).enumerate()
    {
        assert_eq!(
            &fix_rule.name, spec_name,
            "rule #{idx} name mismatch between fixture and spec"
        );
        assert_eq!(
            &fix_rule.pattern, spec_pat,
            "rule #{idx} ({spec_name}) pattern mismatch between fixture and spec"
        );
    }
}

#[test]
fn vendored_fixtures_match_canonical() {
    for name in VENDORED_FIXTURES {
        let canonical = repo_root().join("schema/fixtures").join(name);
        let vendored = crate_dir().join("tests/fixtures").join(name);
        let canonical_bytes = std::fs::read(&canonical)
            .unwrap_or_else(|e| panic!("read {}: {e}", canonical.display()));
        let vendored_bytes =
            std::fs::read(&vendored).unwrap_or_else(|e| panic!("read {}: {e}", vendored.display()));
        assert!(
            canonical_bytes == vendored_bytes,
            "{} differs from schema/fixtures/{name}; run scripts/sync-vendored-schema.sh",
            vendored.display()
        );
    }
}
