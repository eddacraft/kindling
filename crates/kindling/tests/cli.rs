//! Per-command integration tests driving the `kindling-cli` binary against a
//! temp `--db`. Exercises the round-trips (log→status, open→close, pin→unpin→
//! list, search, export→import) and the `--json` shapes.

mod support;

use std::path::PathBuf;

use serde_json::json;
use support::{assert_success, json_stdout, read, stdout, CliEnv};

#[test]
fn log_then_status_counts_observation() {
    let env = CliEnv::new();

    let out = env.run_db(&["log", "hello world", "--kind", "message"]);
    assert_success(&out);
    assert!(stdout(&out).contains("Observation logged"));

    let status = env.run_db(&["status", "--json"]);
    assert_success(&status);
    let v = json_stdout(&status);
    assert_eq!(v["counts"]["observations"], json!(1));
    assert_eq!(v["counts"]["capsules"], json!(0));
    // Activity timestamp present after a log.
    assert!(v["activity"]["latestTimestamp"].is_number());
    assert_status_capability_block(&v);
}

#[test]
fn status_json_capability_block_is_consistent_across_runs() {
    let env = CliEnv::new();
    let _ = env.run_db(&["log", "consistency probe", "--kind", "message"]);

    let first = json_stdout(&env.run_db(&["status", "--json"]));
    let second = json_stdout(&env.run_db(&["status", "--json"]));
    assert_status_capability_block(&first);
    assert_status_capability_block(&second);
    assert_eq!(first["supportedKinds"], second["supportedKinds"]);
    assert_eq!(first["kindRegistry"], second["kindRegistry"]);
    assert_eq!(first["schemaVersion"], second["schemaVersion"]);
    assert_eq!(first["version"], second["version"]);
}

fn assert_status_capability_block(v: &serde_json::Value) {
    assert!(v["version"].is_string());
    assert!(v["schemaVersion"].is_number());
    let kinds = v["supportedKinds"].as_array().expect("supportedKinds");
    assert_eq!(kinds.len(), 9);
    let storage = v["storagePath"].as_str().expect("storagePath");
    assert!(!storage.is_empty());
    let registry = v["kindRegistry"].as_array().expect("kindRegistry");
    assert_eq!(registry.len(), 9);
}

#[test]
fn log_json_has_expected_fields() {
    let env = CliEnv::new();
    let out = env.run_db(&["log", "json shape check", "--json", "--session", "s1"]);
    assert_success(&out);
    let v = json_stdout(&out);
    assert_eq!(v["kind"], json!("message"));
    assert_eq!(v["content"], json!("json shape check"));
    assert_eq!(v["provenance"]["source"], json!("cli"));
    assert_eq!(v["scopeIds"]["sessionId"], json!("s1"));
    assert_eq!(v["redacted"], json!(false));
    assert!(v["id"].is_string());
    assert!(v["ts"].is_number());
}

#[test]
fn invalid_kind_errors_in_json() {
    let env = CliEnv::new();
    let out = env.run_db(&["log", "x", "--kind", "bogus", "--json"]);
    assert!(!out.status.success());
    let stderr = support::stderr(&out);
    let v: serde_json::Value = serde_json::from_str(stderr.trim()).unwrap();
    assert!(v["error"]
        .as_str()
        .unwrap()
        .contains("Invalid kind: 'bogus'"));
}

#[test]
fn capsule_open_then_close_roundtrip() {
    let env = CliEnv::new();

    let open = env.run_db(&["capsule", "open", "--intent", "do a thing", "--json"]);
    assert_success(&open);
    let opened = json_stdout(&open);
    assert_eq!(opened["status"], json!("open"));
    assert_eq!(opened["type"], json!("session"));
    assert_eq!(opened["intent"], json!("do a thing"));
    let id = opened["id"].as_str().unwrap().to_string();

    let close = env.run_db(&["capsule", "close", &id, "--summary", "wrapped up", "--json"]);
    assert_success(&close);
    let closed = json_stdout(&close);
    assert_eq!(closed["status"], json!("closed"));
    assert!(closed["closedAt"].is_number());

    // A summary now exists.
    let status = env.run_db(&["status", "--json"]);
    let v = json_stdout(&status);
    assert_eq!(v["counts"]["summaries"], json!(1));
    assert_eq!(v["counts"]["capsules"], json!(1));
    assert_eq!(v["counts"]["openCapsules"], json!(0));
}

#[test]
fn pin_unpin_and_list_pins() {
    let env = CliEnv::new();

    // Need a real observation to pin to.
    let log = env.run_db(&["log", "pin me", "--json"]);
    assert_success(&log);
    let obs_id = json_stdout(&log)["id"].as_str().unwrap().to_string();

    let pin = env.run_db(&[
        "pin",
        "observation",
        &obs_id,
        "--note",
        "important",
        "--json",
    ]);
    assert_success(&pin);
    let pinned = json_stdout(&pin);
    assert_eq!(pinned["targetType"], json!("observation"));
    assert_eq!(pinned["targetId"], json!(obs_id));
    assert_eq!(pinned["reason"], json!("important"));
    let pin_id = pinned["id"].as_str().unwrap().to_string();

    // list pins shows it (camelCase Pin shape).
    let list = env.run_db(&["list", "pins", "--json"]);
    assert_success(&list);
    let pins = json_stdout(&list);
    assert_eq!(pins.as_array().unwrap().len(), 1);
    assert_eq!(pins[0]["targetType"], json!("observation"));
    assert_eq!(pins[0]["reason"], json!("important"));

    // unpin removes it.
    let unpin = env.run_db(&["unpin", &pin_id, "--json"]);
    assert_success(&unpin);
    let r = json_stdout(&unpin);
    assert_eq!(r["success"], json!(true));
    assert_eq!(r["pinId"], json!(pin_id));

    let list2 = env.run_db(&["list", "pins", "--json"]);
    assert_eq!(json_stdout(&list2).as_array().unwrap().len(), 0);
}

/// GH-652: an empty stored note is treated as missing, so the text output of
/// `pin`, `search` and `list pins` omits the `Note:` line (matching the
/// daemon's context formatter). The JSON output still carries `reason: ""`.
#[test]
fn empty_pin_note_prints_no_note_line() {
    let env = CliEnv::new();

    let log = env.run_db(&["log", "pinned zebra fact", "--json"]);
    assert_success(&log);
    let obs_id = json_stdout(&log)["id"].as_str().unwrap().to_string();

    let pin = env.run_db(&["pin", "observation", &obs_id, "--note", ""]);
    assert_success(&pin);
    let out = stdout(&pin);
    assert!(out.contains("Pin created successfully"), "{out}");
    assert!(!out.contains("Note:"), "pin printed a Note: line:\n{out}");

    let search = env.run_db(&["search", "zebra"]);
    assert_success(&search);
    let out = stdout(&search);
    assert!(out.contains("[PIN]"), "search did not list the pin:\n{out}");
    assert!(
        !out.contains("Note:"),
        "search printed a Note: line:\n{out}"
    );

    let list = env.run_db(&["list", "pins"]);
    assert_success(&list);
    let out = stdout(&list);
    assert!(out.contains(&obs_id), "list did not show the pin:\n{out}");
    assert!(!out.contains("Note:"), "list printed a Note: line:\n{out}");

    // JSON shape is unchanged: the stored empty note round-trips as-is.
    let list_json = env.run_db(&["list", "pins", "--json"]);
    assert_eq!(json_stdout(&list_json)[0]["reason"], json!(""));
}

#[test]
fn forget_redacts_observation() {
    let env = CliEnv::new();

    // Log a searchable observation.
    let log = env.run_db(&["log", "forgettable cli needle", "--json"]);
    assert_success(&log);
    let obs_id = json_stdout(&log)["id"].as_str().unwrap().to_string();

    // It surfaces in search before forgetting.
    let search = env.run_db(&["search", "needle", "--json"]);
    assert_success(&search);
    let before = json_stdout(&search);
    assert!(
        before["candidates"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["entity"]["id"] == json!(obs_id)),
        "observation should surface before forget: {before:#}"
    );

    // Forget it (text mode).
    let forget = env.run_db(&["forget", &obs_id]);
    assert_success(&forget);
    assert!(stdout(&forget).contains(&format!("Redacted observation {obs_id}")));

    // It no longer surfaces in search.
    let search2 = env.run_db(&["search", "needle", "--json"]);
    assert_success(&search2);
    let after = json_stdout(&search2);
    assert!(
        !after["candidates"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["entity"]["id"] == json!(obs_id)),
        "redacted observation must not surface after forget: {after:#}"
    );

    // The raw row shows redacted = 1 and the placeholder content.
    let list = env.run_db(&["list", "observations", "--json"]);
    assert_success(&list);
    let rows = json_stdout(&list);
    let row = rows
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == json!(obs_id))
        .expect("row still present after redact");
    assert_eq!(row["redacted"], json!(1));
    assert_eq!(row["content"], json!("[redacted]"));
}

#[test]
fn forget_json_shape() {
    let env = CliEnv::new();
    let log = env.run_db(&["log", "json forget target", "--json"]);
    let obs_id = json_stdout(&log)["id"].as_str().unwrap().to_string();

    let forget = env.run_db(&["forget", &obs_id, "--json"]);
    assert_success(&forget);
    let v = json_stdout(&forget);
    assert_eq!(v["redacted"], json!(true));
    assert_eq!(v["id"], json!(obs_id));
}

#[test]
fn forget_unknown_observation_errors() {
    let env = CliEnv::new();
    let out = env.run_db(&["forget", "does-not-exist", "--json"]);
    assert!(!out.status.success());
    let v: serde_json::Value = serde_json::from_str(support::stderr(&out).trim()).unwrap();
    assert!(
        v["error"].as_str().unwrap().contains("does-not-exist")
            || v["error"]
                .as_str()
                .unwrap()
                .to_lowercase()
                .contains("not found"),
        "error should mention the missing observation: {v}"
    );
}

#[test]
fn list_observations_uses_raw_row_shape() {
    let env = CliEnv::new();
    env.run_db(&["log", "row shape", "--session", "sess"]);

    let list = env.run_db(&["list", "observations", "--json"]);
    assert_success(&list);
    let rows = json_stdout(&list);
    let row = &rows[0];
    // Raw SQLite columns: snake_case, redacted as integer, scope_ids as string.
    assert_eq!(row["kind"], json!("message"));
    assert_eq!(row["content"], json!("row shape"));
    assert_eq!(row["redacted"], json!(0));
    assert!(row["ts"].is_number());
    assert!(row["scope_ids"].is_string());
    let scope: serde_json::Value =
        serde_json::from_str(row["scope_ids"].as_str().unwrap()).unwrap();
    assert_eq!(scope["sessionId"], json!("sess"));
}

#[test]
fn list_capsules_uses_raw_row_shape() {
    let env = CliEnv::new();
    let open = env.run_db(&["capsule", "open", "--intent", "cap", "--json"]);
    assert_success(&open);

    let list = env.run_db(&["list", "capsules", "--json"]);
    assert_success(&list);
    let rows = json_stdout(&list);
    let row = &rows[0];
    assert_eq!(row["type"], json!("session"));
    assert_eq!(row["intent"], json!("cap"));
    assert_eq!(row["status"], json!("open"));
    assert!(row["opened_at"].is_number());
    assert!(row["closed_at"].is_null());
    assert!(row["scope_ids"].is_string());
}

#[test]
fn search_finds_logged_observation() {
    let env = CliEnv::new();
    env.run_db(&["log", "the quick brown fox jumps"]);

    let search = env.run_db(&["search", "brown fox", "--json"]);
    assert_success(&search);
    let v = json_stdout(&search);
    let candidates = v["candidates"].as_array().unwrap();
    assert!(!candidates.is_empty(), "expected at least one candidate");
    let content = candidates[0]["entity"]["content"].as_str().unwrap();
    assert!(content.contains("brown fox"));
    // Provenance shape present.
    assert_eq!(v["provenance"]["query"], json!("brown fox"));
}

/// GH-311: queries are literal text by default, so file names, paths,
/// hyphenated words and `prefix:` text match as typed.
#[test]
fn search_matches_identifiers_literally_by_default() {
    let env = CliEnv::new();
    assert_success(&env.run_db(&[
        "log",
        "edited src/provider.rs and cache.rs in kindling-server to fix: cache invalidation",
    ]));
    assert_success(&env.run_db(&["log", "unrelated weather note"]));

    for query in [
        "cache.rs",
        "src/provider.rs",
        "kindling-server",
        "fix: cache",
        "what NOT kindling-server",
    ] {
        let search = env.run_db(&["search", query, "--json"]);
        assert_success(&search);
        let v = json_stdout(&search);
        let contents = candidate_contents(&v);
        let expected = usize::from(!query.starts_with("what"));
        assert_eq!(
            contents.len(),
            expected,
            "literal query {query:?} returned {contents:?}"
        );
        assert_eq!(v["provenance"]["query"], json!(query));
    }
}

/// The rest of the #311 examples at CLI level: punctuation-only words, embedded
/// quotes, and literal versus advanced `NOT`.
#[test]
fn search_literal_punctuation_quotes_and_not() {
    let env = CliEnv::new();
    assert_success(&env.run_db(&["log", "built the C++ bindings for user@host"]));
    assert_success(&env.run_db(&["log", "the tool said \"hello\" twice"]));
    assert_success(&env.run_db(&["log", "what is not cached"]));
    assert_success(&env.run_db(&["log", "what is cached"]));

    let count = |args: &[&str]| {
        let out = env.run_db(args);
        assert_success(&out);
        candidate_contents(&json_stdout(&out))
    };

    for (query, expected) in [
        ("C++", "built the C++ bindings for user@host"),
        ("user@host", "built the C++ bindings for user@host"),
        ("said \"hello", "the tool said \"hello\" twice"),
        ("what NOT cached", "what is not cached"),
    ] {
        assert_eq!(
            count(&["search", query, "--json"]),
            [expected],
            "literal {query:?}"
        );
    }

    assert_eq!(
        count(&["search", "what NOT not", "--advanced", "--json"]),
        ["what is cached"],
        "advanced NOT is an operator"
    );
}

/// `--advanced` keeps FTS5 syntax; a malformed advanced query fails loudly
/// instead of looking like "no results".
#[test]
fn search_advanced_keeps_fts5_syntax_and_rejects_malformed_queries() {
    let env = CliEnv::new();
    assert_success(&env.run_db(&["log", "database migration completed"]));

    let prefix = env.run_db(&["search", "datab*", "--advanced", "--json"]);
    assert_success(&prefix);
    assert_eq!(candidate_contents(&json_stdout(&prefix)).len(), 1);

    let literal = env.run_db(&["search", "datab*", "--json"]);
    assert_success(&literal);
    assert!(candidate_contents(&json_stdout(&literal)).is_empty());

    let bad = env.run_db(&["search", "AND OR", "--advanced", "--json"]);
    assert!(!bad.status.success(), "malformed advanced query must fail");
    let err: serde_json::Value = serde_json::from_str(support::stderr(&bad).trim()).unwrap();
    assert!(
        err["error"]
            .as_str()
            .unwrap()
            .contains("invalid search query"),
        "error should name the problem: {err}"
    );

    let bad = env.run_db(&["search", "\"unclosed", "--advanced"]);
    assert!(!bad.status.success(), "malformed advanced query must fail");
    assert!(support::stderr(&bad).contains("invalid search query"));
}

#[test]
fn export_then_import_dry_run_then_import_roundtrip() {
    let src = CliEnv::new();

    // Seed: one observation + one capsule with a summary.
    src.run_db(&["log", "exported observation", "--session", "s"]);
    let open = src.run_db(&["capsule", "open", "--intent", "exported capsule", "--json"]);
    let cap_id = json_stdout(&open)["id"].as_str().unwrap().to_string();
    src.run_db(&[
        "capsule",
        "close",
        &cap_id,
        "--summary",
        "a summary",
        "--json",
    ]);

    let bundle_path = src.path("bundle.json");
    let bundle_str = bundle_path.to_string_lossy().into_owned();
    let export = src.run_db(&[
        "export",
        &bundle_str,
        "--pretty",
        "--timestamp",
        "1700000000000",
        "--json",
    ]);
    assert_success(&export);
    let meta = json_stdout(&export);
    assert_eq!(meta["success"], json!(true));
    assert_eq!(meta["stats"]["observations"], json!(1));
    assert_eq!(meta["stats"]["capsules"], json!(1));
    assert_eq!(meta["stats"]["summaries"], json!(1));

    // The written bundle has the TS-compatible top-level shape.
    let written: serde_json::Value = serde_json::from_str(&read(&bundle_path)).unwrap();
    assert_eq!(written["bundleVersion"], json!("1.0"));
    assert_eq!(written["exportedAt"], json!(1_700_000_000_000i64));
    assert_eq!(written["dataset"]["version"], json!("1.0"));
    assert_eq!(
        written["dataset"]["observations"].as_array().unwrap().len(),
        1
    );
    assert_eq!(
        written["metadata"]["description"],
        json!("Kindling memory export")
    );

    // Import into a FRESH db: dry-run first, then real.
    let dest = CliEnv::new();
    let dry = dest.run_db(&["import", &bundle_str, "--dry-run", "--json"]);
    assert_success(&dry);
    let dryv = json_stdout(&dry);
    assert_eq!(dryv["dryRun"], json!(true));
    assert_eq!(dryv["observations"], json!(1));
    assert_eq!(dryv["capsules"], json!(1));
    assert_eq!(dryv["summaries"], json!(1));
    // Dry run wrote nothing.
    let status_after_dry = dest.run_db(&["status", "--json"]);
    assert_eq!(
        json_stdout(&status_after_dry)["counts"]["observations"],
        json!(0)
    );

    // Real import.
    let imp = dest.run_db(&["import", &bundle_str, "--json"]);
    assert_success(&imp);
    let impv = json_stdout(&imp);
    assert_eq!(impv["dryRun"], json!(false));
    assert_eq!(impv["observations"], json!(1));
    assert_eq!(impv["capsules"], json!(1));
    assert_eq!(impv["summaries"], json!(1));
    assert!(impv["errors"].as_array().unwrap().is_empty());

    // Data is now present in the destination DB.
    let status = dest.run_db(&["status", "--json"]);
    let v = json_stdout(&status);
    assert_eq!(v["counts"]["observations"], json!(1));
    assert_eq!(v["counts"]["capsules"], json!(1));
    assert_eq!(v["counts"]["summaries"], json!(1));

    // Re-import is idempotent (INSERT OR IGNORE → zero new rows).
    let reimp = dest.run_db(&["import", &bundle_str, "--json"]);
    let rv = json_stdout(&reimp);
    assert_eq!(rv["observations"], json!(0));
    assert_eq!(rv["capsules"], json!(0));
}

#[test]
fn import_skips_a_future_dated_summary_and_reports_it() {
    let src = CliEnv::new();
    src.run_db(&["log", "exported observation", "--session", "s"]);
    let open = src.run_db(&["capsule", "open", "--intent", "exported capsule", "--json"]);
    let cap_id = json_stdout(&open)["id"].as_str().unwrap().to_string();
    src.run_db(&[
        "capsule",
        "close",
        &cap_id,
        "--summary",
        "a summary",
        "--json",
    ]);

    let bundle_path = src.path("bundle.json");
    let bundle_str = bundle_path.to_string_lossy().into_owned();
    assert_success(&src.run_db(&["export", &bundle_str, "--json"]));

    // Hand-edit the bundle: push the summary's createdAt far into the future.
    let mut bundle: serde_json::Value = serde_json::from_str(&read(&bundle_path)).unwrap();
    let summary = &mut bundle["dataset"]["summaries"][0];
    let summary_id = summary["id"].as_str().unwrap().to_string();
    summary["createdAt"] = json!(4_102_444_800_000i64); // 2100-01-01
    std::fs::write(&bundle_path, serde_json::to_string(&bundle).unwrap()).unwrap();

    let dest = CliEnv::new();
    let imp = dest.run_db(&["import", &bundle_str, "--json"]);
    assert_success(&imp);
    let v = json_stdout(&imp);
    assert_eq!(v["observations"], json!(1));
    assert_eq!(v["capsules"], json!(1));
    assert_eq!(v["summaries"], json!(0));
    let errors = v["errors"].as_array().unwrap();
    assert_eq!(errors.len(), 1, "{errors:?}");
    let error = errors[0].as_str().unwrap();
    assert!(error.contains(&summary_id), "{error}");
    assert!(error.contains("more than 5 minutes"), "{error}");

    let status = dest.run_db(&["status", "--json"]);
    assert_eq!(json_stdout(&status)["counts"]["summaries"], json!(0));
}

#[test]
fn import_via_daemon_is_rejected() {
    let env = CliEnv::new();
    // Build any bundle file first.
    env.run_db(&["log", "x"]);
    let bundle = env.path("b.json");
    let bundle_s = bundle.to_string_lossy().into_owned();
    env.run_db(&["export", &bundle_s, "--timestamp", "1"]);

    let out = env.run(&["--via-daemon", "import", &bundle_s, "--db", &env.db()]);
    assert!(!out.status.success());
    assert!(support::stderr(&out).contains("--via-daemon is not supported for import"));
}

#[test]
fn unknown_list_entity_errors() {
    let env = CliEnv::new();
    let out = env.run_db(&["list", "widgets", "--json"]);
    assert!(!out.status.success());
    let v: serde_json::Value = serde_json::from_str(support::stderr(&out).trim()).unwrap();
    assert!(v["error"]
        .as_str()
        .unwrap()
        .contains("Unknown entity type: widgets"));
}

#[test]
fn init_creates_database() {
    let env = CliEnv::new();
    let out = env.run_db(&["init", "--json"]);
    assert_success(&out);
    let v = json_stdout(&out);
    assert_eq!(v["database"]["created"], json!(true));
    assert_eq!(v["database"]["existed"], json!(false));
    assert!(v["claudeCode"].is_null());
    assert!(env.db_path.exists());

    // Second init: db now exists.
    let out2 = env.run_db(&["init", "--json"]);
    let v2 = json_stdout(&out2);
    assert_eq!(v2["database"]["created"], json!(false));
    assert_eq!(v2["database"]["existed"], json!(true));
}

/// The two commands that install the Claude Code plugin from this
/// repository's marketplace (`.claude-plugin/marketplace.json`).
const PLUGIN_INSTALL: [&str; 2] = [
    "/plugin marketplace add eddacraft/kindling",
    "/plugin install kindling@kindling-plugins",
];

/// A fresh profile: an isolated HOME (optionally with `~/.claude/`) and a PATH
/// directory (optionally holding a stub `kindling` executable).
fn claude_profile(env: &CliEnv, with_claude_dir: bool, with_binary: bool) -> (PathBuf, PathBuf) {
    let home = env.path("home");
    std::fs::create_dir_all(&home).unwrap();
    if with_claude_dir {
        std::fs::create_dir_all(home.join(".claude")).unwrap();
    }
    let bin_dir = env.path("bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    if with_binary {
        let stub = bin_dir.join(if cfg!(windows) {
            "kindling.exe"
        } else {
            "kindling"
        });
        std::fs::write(&stub, "#!/bin/sh\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
    (home, bin_dir)
}

#[test]
fn init_claude_code_reports_plugin_install_when_detected() {
    let env = CliEnv::new();
    let (home, bin_dir) = claude_profile(&env, true, true);
    let out = env.run_db_with_env(
        &["init", "--claude-code", "--json"],
        &[("HOME", &home), ("USERPROFILE", &home), ("PATH", &bin_dir)],
    );
    assert_success(&out);
    let cc = &json_stdout(&out)["claudeCode"];
    // init does not edit Claude Code's settings; the plugin is installed from
    // inside Claude Code, so `configured` stays false and the commands say how.
    assert_eq!(cc["configured"], json!(false));
    assert_eq!(cc["detected"], json!(true));
    assert_eq!(cc["binaryOnPath"], json!(true));
    assert_eq!(cc["installCommands"], json!(PLUGIN_INSTALL));
    let message = cc["message"].as_str().unwrap();
    assert!(
        !message.contains("PORT-015"),
        "no stale cutover note: {message}"
    );
}

#[test]
fn init_claude_code_flags_missing_claude_and_binary() {
    let env = CliEnv::new();
    let (home, bin_dir) = claude_profile(&env, false, false);
    let out = env.run_db_with_env(
        &["init", "--claude-code", "--json"],
        &[("HOME", &home), ("USERPROFILE", &home), ("PATH", &bin_dir)],
    );
    assert_success(&out);
    let cc = &json_stdout(&out)["claudeCode"];
    assert_eq!(cc["configured"], json!(false));
    assert_eq!(cc["detected"], json!(false));
    assert_eq!(cc["binaryOnPath"], json!(false));
    assert_eq!(cc["installCommands"], json!(PLUGIN_INSTALL));
}

#[test]
fn init_claude_code_human_output_prints_install_commands() {
    let env = CliEnv::new();
    let (home, bin_dir) = claude_profile(&env, true, true);
    let out = env.run_db_with_env(
        &["init", "--claude-code"],
        &[("HOME", &home), ("USERPROFILE", &home), ("PATH", &bin_dir)],
    );
    assert_success(&out);
    let text = stdout(&out);
    for command in PLUGIN_INSTALL {
        assert_eq!(
            text.matches(command).count(),
            1,
            "{command:?} should be listed exactly once in:\n{text}"
        );
    }
}

/// `init --opencode` installs the embedded plugin into OpenCode's user plugin
/// directory, idempotently: a fresh run writes it, an identical re-run is a
/// no-op, and a stale copy is upgraded.
#[test]
fn init_opencode_installs_plugin_idempotently() {
    let env = CliEnv::new();
    let home = env.path("home");
    std::fs::create_dir_all(&home).unwrap();
    let plugin = home
        .join(".config")
        .join("opencode")
        .join("plugins")
        .join("kindling.js");

    let run = |args: &[&str]| {
        let bin = env!("CARGO_BIN_EXE_kindling");
        std::process::Command::new(bin)
            .args(args)
            .env("HOME", &home)
            .env("USERPROFILE", &home)
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env_remove("APPDATA")
            .output()
            .expect("failed to run kindling")
    };

    // Fresh install.
    let out = run(&["init", "--opencode", "--skip-db", "--json"]);
    assert_success(&out);
    let v = json_stdout(&out);
    assert_eq!(v["opencode"]["written"], json!(true));
    assert_eq!(v["opencode"]["existed"], json!(false));
    assert_eq!(v["opencode"]["pluginPath"], json!(plugin.to_string_lossy()));
    assert!(plugin.exists());

    // Identical re-run: idempotent no-op.
    let before = std::fs::read(&plugin).unwrap();
    let out2 = run(&["init", "--opencode", "--skip-db", "--json"]);
    assert_success(&out2);
    let v2 = json_stdout(&out2);
    assert_eq!(v2["opencode"]["written"], json!(false));
    assert_eq!(v2["opencode"]["existed"], json!(true));
    assert_eq!(std::fs::read(&plugin).unwrap(), before);

    // Stale copy: upgraded in place.
    std::fs::write(&plugin, "// stale copy\n").unwrap();
    let out3 = run(&["init", "--opencode", "--skip-db", "--json"]);
    assert_success(&out3);
    let v3 = json_stdout(&out3);
    assert_eq!(v3["opencode"]["written"], json!(true));
    assert_eq!(v3["opencode"]["existed"], json!(true));
    let upgraded = std::fs::read_to_string(&plugin).unwrap();
    assert_ne!(upgraded, "// stale copy\n");
    // The installed file is the real bundle, not a stub.
    assert!(upgraded.contains("id: \"kindling\""));
}

/// `--opencode` is absent from the JSON unless requested.
#[test]
fn init_opencode_is_null_by_default() {
    let env = CliEnv::new();
    let out = env.run_db(&["init", "--json"]);
    assert_success(&out);
    let v = json_stdout(&out);
    assert!(v["opencode"].is_null());
}

// --- CODEX-002: kindling hook --agent selector ------------------------------

/// `kindling hook [--agent <name>] <type>` and the `kindling-hook` symlink
/// entry mode both parse `--agent` before clap: it defaults to `claude` (the
/// default is asserted as `agentId: "claude"` in `hook_golden`), a known agent
/// is accepted, and an unknown agent fails open (one stderr line, exit 0,
/// nothing captured). `stop` is the no-daemon hook type, so the accepted cases
/// never touch a daemon or the real HOME.
#[test]
fn hook_agent_flag() {
    let env = CliEnv::new();
    let bin: &str = env!("CARGO_BIN_EXE_kindling");

    // The `kindling-hook` symlink drop-in (argv[0] basename selects hook mode).
    let link = env.path("kindling-hook");
    #[cfg(unix)]
    std::os::unix::fs::symlink(bin, &link).expect("symlink kindling-hook");
    #[cfg(not(unix))]
    std::fs::copy(bin, &link).expect("copy kindling-hook");
    let link = link.to_string_lossy().into_owned();

    let run = |program: &str, args: &[&str]| {
        std::process::Command::new(program)
            .args(args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .output()
            .expect("run hook")
    };

    // Default (no --agent) and a known --agent are accepted in both entry
    // modes, whether the flag precedes or follows the hook type.
    let accepted: [(&str, Vec<&str>); 6] = [
        (bin, vec!["hook", "stop"]),
        (bin, vec!["hook", "--agent", "codex", "stop"]),
        (bin, vec!["hook", "stop", "--agent", "codex"]),
        (bin, vec!["hook", "--agent=codex", "stop"]),
        (link.as_str(), vec!["stop"]),
        (link.as_str(), vec!["--agent", "codex", "stop"]),
    ];
    for (program, args) in accepted {
        let out = run(program, &args);
        assert!(out.status.success(), "{program} {args:?} exited non-zero");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            !stderr.contains("unknown --agent"),
            "{program} {args:?} rejected a valid agent:\n{stderr}"
        );
    }

    // An unknown agent fails open in both entry modes: exit 0 and a single
    // stderr line, before any stdin parse or daemon attempt.
    // `grok` and `antigravity` are reserved by the spec but not accepted until
    // their capture items land (council amendment 16), and a bare trailing
    // `--agent` is an empty selector, not a silent default.
    let unknown: [(&str, Vec<&str>); 6] = [
        (bin, vec!["hook", "--agent", "bogus", "post-tool-use"]),
        (link.as_str(), vec!["--agent", "bogus", "post-tool-use"]),
        (bin, vec!["hook", "--agent", "grok", "post-tool-use"]),
        (bin, vec!["hook", "--agent", "antigravity", "post-tool-use"]),
        (bin, vec!["hook", "post-tool-use", "--agent"]),
        (link.as_str(), vec!["post-tool-use", "--agent"]),
    ];
    for (program, args) in unknown {
        let out = run(program, &args);
        assert_eq!(out.status.code(), Some(0), "unknown agent must exit 0");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("unknown --agent"),
            "{program} {args:?}: expected the unknown-agent line, got:\n{stderr}"
        );
    }
}

#[test]
fn demo_loads_sample_memory_and_search_finds_jwt() {
    let env = CliEnv::new();
    let out = env.run_db(&["demo", "--reset", "--json"]);
    assert_success(&out);
    let v = json_stdout(&out);
    assert!(v["success"].as_bool().unwrap_or(false));
    assert!(v["imported"]["observations"].as_u64().unwrap_or(0) >= 5);

    // Demo memory is scoped to its own repoId, so search across all repos
    // rather than the git repository the test happens to run inside.
    let search = env.run_db(&["search", "JWT", "--all-repos", "--json"]);
    assert_success(&search);
    let hits = json_stdout(&search);
    assert!(
        hits["candidates"]
            .as_array()
            .map(|a| !a.is_empty())
            .unwrap_or(false)
            || hits["pins"]
                .as_array()
                .map(|a| !a.is_empty())
                .unwrap_or(false)
    );
}

#[test]
fn browse_writes_html_without_opening_browser() {
    let env = CliEnv::new();
    assert_success(&env.run_db(&["demo", "--reset"]));

    let html_path = env.path("browse.html");
    let path = html_path.to_string_lossy();
    let out = env.run_db(&["browse", "--no-open", "--output", &path]);
    assert_success(&out);
    let html = read(&html_path);
    assert!(html.contains("kindling memory"));
    assert!(html.contains("obs-demo-4"));
}

#[test]
fn browse_never_embeds_generic_events() {
    let env = CliEnv::new();
    assert_success(&env.run_db(&["log", "ordinary note", "--json"]));
    {
        let mut svc = kindling_service::KindlingService::open(&env.db_path).unwrap();
        let event = kindling_types::GenericEvent {
            envelope_version: 1,
            schema_name: "example.audit".into(),
            schema_version: 1,
            key: "k".into(),
            scope_ids: kindling_types::ScopeIds::default(),
            payload: b"keyed-marker-payload-015b".to_vec(),
        };
        svc.append_generic_event("0123456789ab", &event, 1).unwrap();
    }

    let html_path = env.path("browse.html");
    let path = html_path.to_string_lossy();
    assert_success(&env.run_db(&["browse", "--no-open", "--output", &path]));
    let html = read(&html_path);
    assert!(html.contains("ordinary note"));
    assert!(
        !html.contains("genericEvents"),
        "browse must not embed generic events"
    );
    assert!(
        !html.contains("a2V5ZWQtbWFya2VyLXBheWxvYWQtMDE1Yg=="),
        "payload leaked"
    );
    assert!(!html.contains("\"2.0\""), "browse bundles stay 1.0");
}

#[test]
fn browse_escapes_script_breakout_in_embedded_json() {
    let env = CliEnv::new();
    let payload = "note </script><script>alert(1)</script> end";
    assert_success(&env.run_db(&["log", payload, "--json"]));

    let html_path = env.path("browse.html");
    let path = html_path.to_string_lossy();
    assert_success(&env.run_db(&["browse", "--no-open", "--output", &path]));
    let html = read(&html_path);

    let script_start = html
        .find("const bundle = ")
        .expect("bundle assignment in HTML");
    let script_end = script_start
        + html[script_start..]
            .find("</script>")
            .expect("bundle script close tag");
    let script_body = &html[script_start..script_end];
    assert!(
        !script_body.contains("</script>"),
        "bundle script block must not contain unescaped </script>: {script_body}"
    );

    let json_start = script_start + "const bundle = ".len();
    let rest = &html[json_start..script_end];
    let json_end = rest
        .find(";\n")
        .or_else(|| rest.find(';'))
        .expect("bundle assignment terminator");
    let bundle: serde_json::Value =
        serde_json::from_str(&rest[..json_end]).expect("bundle must be valid JSON");
    let dataset = bundle.get("dataset").unwrap_or(&bundle);
    let observations = dataset["observations"]
        .as_array()
        .expect("observations array in bundle");
    assert!(
        observations
            .iter()
            .any(|o| o["content"].as_str() == Some(payload)),
        "payload must round-trip in embedded JSON: {bundle:#}"
    );
}

#[test]
fn browse_default_output_is_owner_only() {
    let env = CliEnv::new();
    assert_success(&env.run_db(&["demo", "--reset"]));

    let out = env.run_db(&["browse", "--no-open"]);
    assert_success(&out);
    let path = stdout(&out).trim().to_string();
    let metadata = std::fs::metadata(&path).unwrap();
    assert!(!metadata.file_type().is_symlink());

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(metadata.permissions().mode() & 0o777, 0o600);
    }
}

#[test]
fn stats_json_on_empty_database_is_zero_filled() {
    let env = CliEnv::new();
    let out = env.run_db(&["stats", "--json"]);
    assert_success(&out);
    let v = json_stdout(&out);
    assert_eq!(v["observations"]["total"], json!(0));
    assert_eq!(v["observations"]["latestTimestamp"], json!(null));
    let by_kind = v["observations"]["byKind"].as_object().unwrap();
    assert_eq!(by_kind.len(), 9);
    assert!(by_kind.values().all(|n| n == &json!(0)));
    assert_eq!(v["capsules"]["byType"]["session"], json!(0));
    assert_eq!(v["capsules"]["byType"]["pocketflow_node"], json!(0));
    assert_eq!(v["pins"]["total"], json!(0));
    assert_eq!(v["summaries"], json!(0));
}

#[test]
fn stats_json_counts_kinds_capsules_pins_and_latest_ts() {
    let env = CliEnv::new();

    let open = env.run_db(&["capsule", "open", "--intent", "stats probe", "--json"]);
    assert_success(&open);
    let cap_id = json_stdout(&open)["id"].as_str().unwrap().to_string();
    let log = env.run_db(&["log", "keep me", "--kind", "message", "--json"]);
    assert_success(&log);
    let keep_id = json_stdout(&log)["id"].as_str().unwrap().to_string();
    assert_success(&env.run_db(&["log", "cargo test", "--kind", "command"]));
    let secret = env.run_db(&["log", "hush-hush-stats-probe", "--kind", "error", "--json"]);
    assert_success(&secret);
    let secret_id = json_stdout(&secret)["id"].as_str().unwrap().to_string();
    assert_success(&env.run_db(&["forget", &secret_id]));
    assert_success(&env.run_db(&["pin", "observation", &keep_id]));
    assert_success(&env.run_db(&["capsule", "close", &cap_id, "--summary", "done"]));

    let out = env.run_db(&["stats", "--json"]);
    assert_success(&out);
    let raw = stdout(&out);
    assert!(
        !raw.contains("hush-hush-stats-probe"),
        "stats must not leak redacted content"
    );
    let v = json_stdout(&out);
    assert_eq!(v["observations"]["total"], json!(3));
    assert_eq!(v["observations"]["redacted"], json!(1));
    assert_eq!(v["observations"]["byKind"]["message"], json!(1));
    assert_eq!(v["observations"]["byKind"]["command"], json!(1));
    assert_eq!(v["observations"]["byKind"]["error"], json!(1));
    assert_eq!(v["observations"]["byKind"]["tool_call"], json!(0));
    assert!(v["observations"]["latestTimestamp"].is_number());
    assert!(v["observations"]["latestDate"].is_string());
    assert_eq!(v["capsules"]["total"], json!(1));
    assert_eq!(v["capsules"]["closed"], json!(1));
    assert_eq!(v["capsules"]["byType"]["session"], json!(1));
    assert_eq!(v["summaries"], json!(1));
    assert_eq!(v["pins"]["total"], json!(1));
    assert_eq!(v["pins"]["active"], json!(1));
    assert_eq!(v["pins"]["byTarget"]["observation"], json!(1));

    // Read-only and deterministic: a second run is identical.
    let again = env.run_db(&["stats", "--json"]);
    assert_eq!(raw, stdout(&again));
}

#[test]
fn stats_text_output_has_table_sections() {
    let env = CliEnv::new();
    assert_success(&env.run_db(&["log", "table probe", "--kind", "message"]));
    let out = env.run_db(&["stats"]);
    assert_success(&out);
    let text = stdout(&out);
    for heading in [
        "Kindling Memory Stats",
        "Observations",
        "Capsules",
        "Pins",
        "Activity",
    ] {
        assert!(text.contains(heading), "missing {heading} in:\n{text}");
    }
    assert!(text.contains("message"));
    assert!(text.contains("Latest"));
}

// --- C3: workspace auto-detection for the default search repo ---------------

/// Candidate observation contents from a `search --json` result.
fn candidate_contents(v: &serde_json::Value) -> Vec<String> {
    v["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["entity"]["content"].as_str().unwrap().to_string())
        .collect()
}

/// Seed one observation scoped to `repo` and one scoped to another repo, both
/// matching the query "lantern".
fn seed_two_repos(env: &CliEnv, repo: &str) {
    assert_success(&env.run_db(&["log", "lantern here", "--repo", repo]));
    assert_success(&env.run_db(&["log", "lantern elsewhere", "--repo", "other-repo"]));
}

/// Without `--repo`, search covers the whole project database, whatever
/// `repoId` its rows carry (#343).
#[test]
fn search_defaults_to_the_whole_project_database() {
    let env = CliEnv::new();
    let root = env.git_repo("proj");
    seed_two_repos(&env, &root.to_string_lossy());

    let out = env.run_db_in(&root, &["search", "lantern", "--json"]);
    assert_success(&out);
    let v = json_stdout(&out);
    let mut contents = candidate_contents(&v);
    contents.sort();
    assert_eq!(contents, vec!["lantern elsewhere", "lantern here"]);
    assert!(v["provenance"]["scopeIds"].get("repoId").is_none());
}

#[test]
fn search_defaults_to_the_whole_project_database_from_nested_dir() {
    let env = CliEnv::new();
    let root = env.git_repo("proj");
    let nested = root.join("src").join("deep");
    std::fs::create_dir_all(&nested).unwrap();
    seed_two_repos(&env, &root.to_string_lossy());

    let out = env.run_db_in(&nested, &["search", "lantern", "--json"]);
    assert_success(&out);
    let mut contents = candidate_contents(&json_stdout(&out));
    contents.sort();
    assert_eq!(contents, vec!["lantern elsewhere", "lantern here"]);
}

#[test]
fn search_explicit_repo_overrides_detection() {
    let env = CliEnv::new();
    let root = env.git_repo("proj");
    seed_two_repos(&env, &root.to_string_lossy());

    let out = env.run_db_in(
        &root,
        &["search", "lantern", "--repo", "other-repo", "--json"],
    );
    assert_success(&out);
    let v = json_stdout(&out);
    assert_eq!(
        candidate_contents(&v),
        vec!["lantern elsewhere".to_string()]
    );
    assert_eq!(v["provenance"]["scopeIds"]["repoId"], json!("other-repo"));
}

/// `--all-repos` is now the default; it is still accepted.
#[test]
fn search_all_repos_is_still_accepted() {
    let env = CliEnv::new();
    let root = env.git_repo("proj");
    seed_two_repos(&env, &root.to_string_lossy());

    let out = env.run_db_in(&root, &["search", "lantern", "--all-repos", "--json"]);
    assert_success(&out);
    let v = json_stdout(&out);
    let mut contents = candidate_contents(&v);
    contents.sort();
    assert_eq!(contents, vec!["lantern elsewhere", "lantern here"]);
    assert!(v["provenance"]["scopeIds"].get("repoId").is_none());
}

#[test]
fn search_rejects_repo_with_all_repos() {
    let env = CliEnv::new();
    let out = env.run_db(&["search", "x", "--repo", "r", "--all-repos"]);
    assert!(!out.status.success());
    assert!(support::stderr(&out).contains("cannot be used with"));
}

#[test]
fn search_text_output_names_the_repo_scope() {
    let env = CliEnv::new();
    let root = env.git_repo("proj");
    let out = env.run_db_in(&root, &["search", "lantern"]);
    assert_success(&out);
    let text = stdout(&out);
    assert!(
        text.contains("Repo: all (the whole project database)"),
        "{text}"
    );

    let out = env.run_db_in(&root, &["search", "lantern", "--repo", "other-repo"]);
    assert_success(&out);
    let text = stdout(&out);
    assert!(text.contains("Repo: other-repo\n"), "{text}");
}

#[test]
fn log_defaults_repo_to_git_root_and_search_finds_it() {
    let env = CliEnv::new();
    let root = env.git_repo("proj");
    let nested = root.join("sub");
    std::fs::create_dir_all(&nested).unwrap();

    let log = env.run_db_in(&nested, &["log", "lantern logged", "--json"]);
    assert_success(&log);
    assert_eq!(
        json_stdout(&log)["scopeIds"]["repoId"],
        json!(root.to_string_lossy())
    );

    let out = env.run_db_in(&root, &["search", "lantern", "--json"]);
    assert_success(&out);
    assert_eq!(
        candidate_contents(&json_stdout(&out)),
        vec!["lantern logged".to_string()]
    );
}

#[test]
fn search_outside_git_applies_no_repo_scope() {
    let env = CliEnv::new();
    let plain = env.path("plain");
    std::fs::create_dir_all(&plain).unwrap();
    // Skip on hosts where the temp dir itself sits inside a git checkout.
    let probe = std::process::Command::new("git")
        .args(["rev-parse", "--is-inside-work-tree"])
        .current_dir(&plain)
        .output()
        .unwrap();
    if probe.status.success() {
        return;
    }
    seed_two_repos(&env, "some-repo");

    let out = env.run_db_in(&plain, &["search", "lantern", "--json"]);
    assert_success(&out);
    let v = json_stdout(&out);
    assert_eq!(candidate_contents(&v).len(), 2);
    assert!(v["provenance"]["scopeIds"].get("repoId").is_none());
}

// --- C5: kindling wrap (command capture with exit code) ----------------------

#[test]
fn wrap_logs_command_observation_with_exit_code() {
    let env = CliEnv::new();
    let db = env.db();

    // Transparent mode relays the child's stdout.
    let out = env.run(&["wrap", "--db", &db, "--", "echo", "hello"]);
    assert_success(&out);
    assert!(stdout(&out).contains("hello"));

    // The run is recorded as a command observation with exitCode 0.
    let search = env.run_db(&["search", "hello", "--json"]);
    assert_success(&search);
    let v = json_stdout(&search);
    let cands = v["candidates"].as_array().expect("candidates");
    assert!(!cands.is_empty(), "expected a match for 'hello': {v}");
    let entity = &cands[0]["entity"];
    assert_eq!(entity["kind"], json!("command"));
    assert_eq!(entity["content"], json!("echo hello"));
    assert_eq!(entity["provenance"]["source"], json!("cli"));
    assert_eq!(entity["provenance"]["exitCode"], json!(0));
    assert!(entity["provenance"]["stdout"]
        .as_str()
        .unwrap()
        .contains("hello"));
}

#[test]
fn wrap_propagates_child_exit_code() {
    let env = CliEnv::new();
    let db = env.db();
    let out = env.run(&["wrap", "--db", &db, "--", "sh", "-c", "exit 7"]);
    assert_eq!(out.status.code(), Some(7));
}

#[test]
fn wrap_json_reports_observation_and_exit_code() {
    let env = CliEnv::new();
    let db = env.db();
    let out = env.run(&[
        "wrap",
        "--db",
        &db,
        "--json",
        "--",
        "sh",
        "-c",
        "echo hi; exit 3",
    ]);
    // wrap exits with the child's code even in --json mode.
    assert_eq!(out.status.code(), Some(3));
    let v = json_stdout(&out);
    assert_eq!(v["kind"], json!("command"));
    assert_eq!(v["provenance"]["exitCode"], json!(3));
    assert_eq!(v["provenance"]["stdout"], json!("hi\n"));
}

#[test]
fn wrap_relays_full_output_but_bounds_capture() {
    let env = CliEnv::new();
    let db = env.db();
    let out = env.run(&[
        "wrap",
        "--db",
        &db,
        "--",
        "sh",
        "-c",
        "head -c 3000 /dev/zero | tr '\\0' 'a'",
    ]);
    assert_success(&out);
    assert_eq!(stdout(&out).len(), 3000, "relay must forward full output");

    // The stored capture is bounded and truncated, unlike the relay.
    let search = env.run_db(&["search", "head", "--json"]);
    assert_success(&search);
    let cap = json_stdout(&search)["candidates"][0]["entity"]["provenance"]["stdout"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(cap, "...");
}

/// When the reader of `wrap`'s stdout goes away, `wrap` must stop relaying and
/// close the child's pipe, so an endless producer ends the way it would in a
/// plain pipeline (`yes | head -n 1`) instead of running forever (#399).
#[cfg(unix)]
#[test]
fn wrap_stops_an_endless_producer_when_its_stdout_closes() {
    use std::io::{BufRead, BufReader};
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    let env = CliEnv::new();
    let db = env.db();
    let mut wrap = Command::new(env!("CARGO_BIN_EXE_kindling"))
        .args(["wrap", "--db", &db, "--", "yes"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn kindling wrap");

    let mut out = BufReader::new(wrap.stdout.take().unwrap());
    let mut line = String::new();
    out.read_line(&mut line).unwrap();
    assert_eq!(line, "y\n", "wrap relays the producer's output");
    // The downstream reader exits, like `head -n 1` after its first line.
    drop(out);

    let deadline = Instant::now() + Duration::from_secs(10);
    let status = loop {
        if let Some(status) = wrap.try_wait().unwrap() {
            break status;
        }
        if Instant::now() >= deadline {
            // Killing wrap closes the producer's pipe, so `yes` cannot outlive
            // the test either.
            let _ = wrap.kill();
            let _ = wrap.wait();
            panic!("wrap kept the producer running after its stdout closed");
        }
        std::thread::sleep(Duration::from_millis(20));
    };

    // `yes` dies of SIGPIPE once wrap closes its pipe; wrap propagates that as
    // 128 + 13, as a shell would.
    assert_eq!(status.code(), Some(141));

    // The run is still recorded, with the producer's exit status.
    let search = env.run_db(&["search", "yes", "--json"]);
    assert_success(&search);
    let entity = &json_stdout(&search)["candidates"][0]["entity"];
    assert_eq!(entity["content"], json!("yes"));
    assert_eq!(entity["provenance"]["exitCode"], json!(141));
}

/// Run `kindling wrap --json -- sh -c <script>` and wait for it, failing the
/// test (instead of hanging) when wrap outlives `limit`.
#[cfg(unix)]
fn wrap_json_with_limit(
    env: &CliEnv,
    script: &str,
    limit: std::time::Duration,
) -> (
    std::process::ExitStatus,
    std::time::Duration,
    serde_json::Value,
) {
    use std::io::Read;
    use std::process::{Command, Stdio};
    use std::time::Instant;

    let db = env.db();
    let started = Instant::now();
    let mut wrap = Command::new(env!("CARGO_BIN_EXE_kindling"))
        .args(["wrap", "--db", &db, "--json", "--", "sh", "-c", script])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn kindling wrap");
    let status = loop {
        if let Some(status) = wrap.try_wait().unwrap() {
            break status;
        }
        if started.elapsed() >= limit {
            let _ = wrap.kill();
            let _ = wrap.wait();
            panic!("wrap was still waiting after {limit:?}");
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    };
    let elapsed = started.elapsed();
    let mut out = String::new();
    wrap.stdout
        .take()
        .unwrap()
        .read_to_string(&mut out)
        .unwrap();
    let v: serde_json::Value = serde_json::from_str(&out).expect("wrap --json output");
    (status, elapsed, v)
}

/// A background descendant that keeps the output pipes open must not keep
/// `wrap` waiting once the direct child has exited (#385). wrap stops reading
/// after a bounded grace period, records what it captured, and still exits
/// with the direct child's code.
#[cfg(unix)]
#[test]
fn wrap_returns_when_a_background_descendant_holds_its_pipes() {
    let env = CliEnv::new();
    let (status, elapsed, v) = wrap_json_with_limit(
        &env,
        "echo before; printf 'unfinished'; sleep 20 & exit 5",
        std::time::Duration::from_secs(10),
    );
    assert_eq!(status.code(), Some(5));
    assert!(
        elapsed < std::time::Duration::from_secs(8),
        "wrap waited {elapsed:?} for the descendant"
    );
    assert_eq!(v["provenance"]["exitCode"], json!(5));
    assert_eq!(v["provenance"]["stdout"], json!("before ..."));
}

/// Output a descendant writes shortly after the direct child exits, within
/// the grace period, is still relayed and captured (#385).
#[cfg(unix)]
#[test]
fn wrap_captures_descendant_output_within_the_grace_period() {
    let env = CliEnv::new();
    let (status, _, v) = wrap_json_with_limit(
        &env,
        "(sleep 0.3; echo late) & echo early",
        std::time::Duration::from_secs(10),
    );
    assert_eq!(status.code(), Some(0));
    assert_eq!(v["provenance"]["stdout"], json!("early\nlate\n"));
}
// --- C7: search filters (--kind, --after, --before) -------------------------

#[test]
fn search_kind_filter_restricts_to_matching_kind() {
    let env = CliEnv::new();
    assert_success(&env.run_db(&["log", "alpha message", "--kind", "message"]));
    assert_success(&env.run_db(&["log", "alpha command", "--kind", "command"]));

    // Without --kind: both candidates match "alpha".
    let all = env.run_db(&["search", "alpha", "--json"]);
    assert_success(&all);
    assert_eq!(candidate_contents(&json_stdout(&all)).len(), 2);

    // With --kind command: only the command observation.
    let cmd = env.run_db(&["search", "alpha", "--kind", "command", "--json"]);
    assert_success(&cmd);
    assert_eq!(
        candidate_contents(&json_stdout(&cmd)),
        vec!["alpha command".to_string()]
    );

    // With --kind error: no matches.
    let err = env.run_db(&["search", "alpha", "--kind", "error", "--json"]);
    assert_success(&err);
    assert_eq!(candidate_contents(&json_stdout(&err)).len(), 0);
}

#[test]
fn search_after_before_epoch_ms_filters() {
    let env = CliEnv::new();
    assert_success(&env.run_db(&["log", "timely", "--kind", "message"]));

    let after = env.run_db(&["search", "timely", "--after", "0", "--json"]);
    assert_success(&after);
    assert_eq!(candidate_contents(&json_stdout(&after)).len(), 1);

    let before = env.run_db(&["search", "timely", "--before", "0", "--json"]);
    assert_success(&before);
    assert_eq!(candidate_contents(&json_stdout(&before)).len(), 0);
}

#[test]
fn search_after_relative_time() {
    let env = CliEnv::new();
    assert_success(&env.run_db(&["log", "recent thing", "--kind", "message"]));

    let after = env.run_db(&["search", "recent", "--after", "1 week ago", "--json"]);
    assert_success(&after);
    assert_eq!(candidate_contents(&json_stdout(&after)).len(), 1);

    let before = env.run_db(&["search", "recent", "--before", "1 week ago", "--json"]);
    assert_success(&before);
    assert_eq!(candidate_contents(&json_stdout(&before)).len(), 0);
}

#[test]
fn search_kind_filter_applies_before_max_limit() {
    let env = CliEnv::new();
    // Three command observations (oldest), then fifteen message observations
    // (newest). Without filtering before the limit, `--max 3` would return the
    // three newest messages and `--kind command` would drop them all.
    for i in 0..3 {
        assert_success(&env.run_db(&["log", &format!("common cmd {i}"), "--kind", "command"]));
    }
    for i in 0..15 {
        assert_success(&env.run_db(&["log", &format!("common noise {i}"), "--kind", "message"]));
    }

    let out = env.run_db(&[
        "search", "common", "--kind", "command", "--max", "3", "--json",
    ]);
    assert_success(&out);
    let v = json_stdout(&out);
    let contents = candidate_contents(&v);
    assert_eq!(
        contents.len(),
        3,
        "expected 3 command matches: {contents:?}"
    );
    assert!(contents.iter().all(|c| c.contains("common cmd")));
    // Provenance reflects the filtered, re-limited result.
    assert_eq!(v["provenance"]["returnedCandidates"], json!(3));
}

#[test]
fn search_kind_filter_sees_matches_beyond_the_default_candidate_limit() {
    let env = CliEnv::new();
    // Twelve messages match "common" more strongly than the three commands, so
    // a filtered search must look past the default 10 candidates to find them.
    for i in 0..12 {
        assert_success(&env.run_db(&[
            "log",
            &format!("common common common noise {i}"),
            "--kind",
            "message",
        ]));
    }
    for i in 0..3 {
        assert_success(&env.run_db(&[
            "log",
            &format!("common cmd {i} with a much longer tail of words"),
            "--kind",
            "command",
        ]));
    }

    let out = env.run_db(&["search", "common", "--kind", "command", "--json"]);
    assert_success(&out);
    let contents = candidate_contents(&json_stdout(&out));
    assert_eq!(
        contents.len(),
        3,
        "expected 3 command matches: {contents:?}"
    );
    assert!(
        !support::stderr(&out).contains("filtered only the top"),
        "15 matches is far below the cap, so no cap note: {}",
        support::stderr(&out)
    );
}

#[test]
fn search_filter_notes_when_the_candidate_cap_is_hit() {
    // Seed one observation, export it, and clone it past the 10,000-candidate
    // cap so the import builds a large match set in one transaction.
    let src = CliEnv::new();
    assert_success(&src.run_db(&["log", "common seed", "--kind", "message"]));
    let bundle_path = src.path("bundle.json");
    let bundle_str = bundle_path.to_string_lossy().into_owned();
    assert_success(&src.run_db(&["export", &bundle_str, "--json"]));

    let mut bundle: serde_json::Value = serde_json::from_str(&read(&bundle_path)).unwrap();
    let seed = bundle["dataset"]["observations"][0].clone();
    let observations: Vec<serde_json::Value> = (0..10_001)
        .map(|i| {
            let mut o = seed.clone();
            o["id"] = json!(format!("obs-{i:05}"));
            o["content"] = json!(format!("common message {i}"));
            o
        })
        .collect();
    bundle["dataset"]["observations"] = json!(observations);
    std::fs::write(&bundle_path, serde_json::to_string(&bundle).unwrap()).unwrap();
    assert_success(&src.run_db(&["import", &bundle_str, "--json"]));

    // JSON mode: stdout stays valid JSON; the note goes to stderr.
    let out = src.run_db(&["search", "common", "--kind", "command", "--json"]);
    assert_success(&out);
    assert!(candidate_contents(&json_stdout(&out)).is_empty());
    let err = support::stderr(&out);
    assert!(
        err.contains("filtered only the top 10000 matches"),
        "expected a cap note on stderr, got: {err}"
    );

    // Text mode: the note is part of the printed results.
    let out = src.run_db(&["search", "common", "--kind", "command"]);
    assert_success(&out);
    assert!(
        stdout(&out).contains("filtered only the top 10000 matches"),
        "expected a cap note in the output, got: {}",
        stdout(&out)
    );
}

// --- C6: kindling tui -------------------------------------------------------

#[test]
fn tui_with_empty_db_prints_hint() {
    let env = CliEnv::new();
    let out = env.run_db(&["tui"]);
    assert_success(&out);
    assert!(stdout(&out).contains("No memory to browse"));
}

#[test]
fn tui_without_terminal_errors_cleanly() {
    let env = CliEnv::new();
    assert_success(&env.run_db(&["log", "hello", "--kind", "message"]));

    // Captured (non-TTY) stdout makes the TUI refuse, with a clean error
    // rather than a panic.
    let out = env.run_db(&["tui"]);
    assert!(!out.status.success());
    assert!(
        support::stderr(&out).contains("interactive terminal"),
        "stderr: {}",
        support::stderr(&out)
    );
}

#[test]
fn tui_rejects_json_before_opening_database() {
    let env = CliEnv::new();
    let db = env.db();
    assert!(!std::path::Path::new(&db).exists());
    let out = env.run_db(&["tui", "--json"]);
    assert!(!out.status.success(), "JSON mode must be rejected");
    assert!(stdout(&out).is_empty());
    let err: serde_json::Value = serde_json::from_slice(&out.stderr).unwrap();
    assert!(err["error"]
        .as_str()
        .unwrap()
        .contains("does not support --json"));
    assert!(
        !std::path::Path::new(&db).exists(),
        "rejection must not create a database"
    );
    assert_success(&env.run_db(&["log", "hello", "--kind", "message"]));
    let out = env.run_db(&["tui", "--json"]);
    let err: serde_json::Value = serde_json::from_slice(&out.stderr).unwrap();
    assert!(err["error"]
        .as_str()
        .unwrap()
        .contains("does not support --json"));
}

// --- GH-347: exclude sessions from retrieval candidates ----------------------

/// Session ids of the candidates in a `search --json` result.
fn candidate_sessions(v: &serde_json::Value) -> Vec<String> {
    v["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| {
            c["entity"]["scopeIds"]["sessionId"]
                .as_str()
                .unwrap_or("")
                .to_string()
        })
        .collect()
}

#[test]
fn search_exclude_session_leaves_out_the_current_session() {
    let env = CliEnv::new();
    assert_success(&env.run_db(&[
        "log",
        "parser error path fixed by bounding the lookahead",
        "--session",
        "old-session",
    ]));
    // The issue captures these through `kindling hook post-tool-use`; `log`
    // stores the same matching content in session `current` without a daemon.
    assert_success(&env.run_db(&["log", "rg 'parser error' src/", "--session", "current"]));
    assert_success(&env.run_db(&[
        "log",
        "kindling search parser error",
        "--session",
        "current",
    ]));

    let all = env.run_db(&["search", "parser error", "--all-repos", "--json"]);
    assert_success(&all);
    assert_eq!(candidate_sessions(&json_stdout(&all)).len(), 3);

    let out = env.run_db(&[
        "search",
        "parser error",
        "--all-repos",
        "--exclude-session",
        "current",
        "--json",
    ]);
    assert_success(&out);
    assert_eq!(candidate_sessions(&json_stdout(&out)), vec!["old-session"]);
}

#[test]
fn search_exclude_session_is_repeatable() {
    let env = CliEnv::new();
    for session in ["a", "b", "c"] {
        assert_success(&env.run_db(&["log", "lantern note", "--session", session]));
    }
    let out = env.run_db(&[
        "search",
        "lantern",
        "--all-repos",
        "--exclude-session",
        "a",
        "--exclude-session",
        "b",
        "--json",
    ]);
    assert_success(&out);
    assert_eq!(candidate_sessions(&json_stdout(&out)), vec!["c"]);
}
