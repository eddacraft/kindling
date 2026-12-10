//! Regression tests for GH-167: `export` and `browse` must refuse an output
//! path that resolves to the source database (direct, symlink, or hard link).

mod support;

use support::{assert_success, json_stdout, stderr, stdout, CliEnv};

/// Create `link` as a hard link to `target`, returning `false` to skip the
/// test on a Unix filesystem without hard links. On Windows the link must
/// succeed: the Windows CI job exists to prove the guard there (#431), so a
/// silent skip would hide a regression.
fn hard_link_or_skip(target: &std::path::Path, link: &std::path::Path) -> bool {
    match std::fs::hard_link(target, link) {
        Ok(()) => true,
        Err(err) if cfg!(windows) => panic!("hard_link failed on Windows: {err}"),
        Err(_) => false,
    }
}

/// Re-open the database with a read (`list observations --json`) and assert the
/// seven demo observations still exist and are intact, proving a rejected
/// export/browse did not corrupt or empty the store.
fn assert_demo_observations_intact(env: &CliEnv) {
    let out = env.run_db(&["list", "observations", "--json"]);
    assert_success(&out);
    let rows = json_stdout(&out);
    let rows = rows.as_array().unwrap_or_else(|| {
        panic!(
            "`list observations --json` was not an array:\n{}",
            stdout(&out)
        )
    });
    assert_eq!(
        rows.len(),
        7,
        "demo observations lost after rejection:\n{}",
        stdout(&out)
    );
    let ids: Vec<&str> = rows
        .iter()
        .filter_map(|row| row.get("id").and_then(serde_json::Value::as_str))
        .collect();
    assert!(
        ids.contains(&"obs-demo-1") && ids.contains(&"obs-demo-7"),
        "demo observation IDs changed after rejection: {ids:?}"
    );
}

#[test]
fn export_refuses_the_source_database_directly() {
    let env = CliEnv::new();
    assert_success(&env.run_db(&["demo", "--reset"]));

    let out = env.run_db(&["export", &env.db()]);
    assert!(!out.status.success());
    // "it is the source database" is the identity refusal; the fail-closed
    // refusal ("cannot confirm it is not the source database") must not pass.
    assert!(
        stderr(&out).contains("it is the source database"),
        "{}",
        stderr(&out)
    );
    assert_demo_observations_intact(&env);
}

#[cfg(unix)]
#[test]
fn export_refuses_a_symlink_to_the_source_database() {
    let env = CliEnv::new();
    assert_success(&env.run_db(&["demo", "--reset"]));

    let link = env.path("export-link.json");
    std::os::unix::fs::symlink(&env.db_path, &link).unwrap();

    let out = env.run_db(&["export", &link.to_string_lossy()]);
    assert!(!out.status.success());
    // "it is the source database" is the identity refusal; the fail-closed
    // refusal ("cannot confirm it is not the source database") must not pass.
    assert!(
        stderr(&out).contains("it is the source database"),
        "{}",
        stderr(&out)
    );
    assert_demo_observations_intact(&env);
}

// Runs on every platform: on Windows, opened-file identity (volume serial and
// file index) is what tells a hard link from a distinct file (#431).
#[test]
fn export_refuses_a_hard_link_to_the_source_database() {
    let env = CliEnv::new();
    assert_success(&env.run_db(&["demo", "--reset"]));

    let hard = env.path("export-hardlink.json");
    if !hard_link_or_skip(&env.db_path, &hard) {
        return;
    }

    let out = env.run_db(&["export", &hard.to_string_lossy()]);
    assert!(!out.status.success());
    // "it is the source database" is the identity refusal; the fail-closed
    // refusal ("cannot confirm it is not the source database") must not pass.
    assert!(
        stderr(&out).contains("it is the source database"),
        "{}",
        stderr(&out)
    );
    assert_demo_observations_intact(&env);
}

#[test]
fn export_allows_a_normal_output_path() {
    let env = CliEnv::new();
    assert_success(&env.run_db(&["demo", "--reset"]));

    let out_path = env.path("bundle.json");
    let out = env.run_db(&["export", &out_path.to_string_lossy()]);
    assert_success(&out);
    assert!(out_path.exists());
}

#[test]
fn browse_refuses_the_source_database_via_output() {
    let env = CliEnv::new();
    assert_success(&env.run_db(&["demo", "--reset"]));

    let out = env.run_db(&["browse", "--no-open", "--output", &env.db()]);
    assert!(!out.status.success());
    // "it is the source database" is the identity refusal; the fail-closed
    // refusal ("cannot confirm it is not the source database") must not pass.
    assert!(
        stderr(&out).contains("it is the source database"),
        "{}",
        stderr(&out)
    );
    assert_demo_observations_intact(&env);
}

#[cfg(unix)]
#[test]
fn browse_refuses_a_symlink_to_the_source_database() {
    let env = CliEnv::new();
    assert_success(&env.run_db(&["demo", "--reset"]));

    let link = env.path("browse-link.html");
    std::os::unix::fs::symlink(&env.db_path, &link).unwrap();

    let out = env.run_db(&["browse", "--no-open", "--output", &link.to_string_lossy()]);
    assert!(!out.status.success());
    // "it is the source database" is the identity refusal; the fail-closed
    // refusal ("cannot confirm it is not the source database") must not pass.
    assert!(
        stderr(&out).contains("it is the source database"),
        "{}",
        stderr(&out)
    );
    assert_demo_observations_intact(&env);
}

// Runs on every platform: on Windows, opened-file identity (volume serial and
// file index) is what tells a hard link from a distinct file (#431).
#[test]
fn browse_refuses_a_hard_link_to_the_source_database() {
    let env = CliEnv::new();
    assert_success(&env.run_db(&["demo", "--reset"]));

    let hard = env.path("browse-hardlink.html");
    if !hard_link_or_skip(&env.db_path, &hard) {
        return;
    }

    let out = env.run_db(&["browse", "--no-open", "--output", &hard.to_string_lossy()]);
    assert!(!out.status.success());
    // "it is the source database" is the identity refusal; the fail-closed
    // refusal ("cannot confirm it is not the source database") must not pass.
    assert!(
        stderr(&out).contains("it is the source database"),
        "{}",
        stderr(&out)
    );
    assert_demo_observations_intact(&env);
}

#[test]
fn browse_allows_a_normal_output_path() {
    let env = CliEnv::new();
    assert_success(&env.run_db(&["demo", "--reset"]));

    let out_path = env.path("browse.html");
    let out = env.run_db(&[
        "browse",
        "--no-open",
        "--output",
        &out_path.to_string_lossy(),
    ]);
    assert_success(&out);
    assert!(out_path.exists());
}
