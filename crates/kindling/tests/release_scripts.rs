//! Failure-injection tests for GH-194: release evidence capture and publish
//! dry-run must record each check's status and must not report success after
//! a failed fmt, clippy, install, or unexpected cargo error.

#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use tempfile::TempDir;

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .expect("workspace root")
        .to_path_buf()
}

fn write_exec(path: &Path, body: &str) {
    fs::write(path, body).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn combined(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn git(cwd: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env("GIT_AUTHOR_NAME", "kindling-test")
        .env("GIT_AUTHOR_EMAIL", "kindling-test@example.com")
        .env("GIT_COMMITTER_NAME", "kindling-test")
        .env("GIT_COMMITTER_EMAIL", "kindling-test@example.com")
        .output()
        .expect("git");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

const APS_SNIPPET: &str = "\
## Purpose
## Work Items
**Last reviewed:** 2026-01-01
| ID     | Owner  | Status      |
";

const CARGO_STUB: &str = r#"#!/bin/sh
printf 'cargo %s\n' "$*" >> "${STUB_DIR}/invocations"
args=" $* "
case "$args" in
  *" fmt "*)
    if [ "${FAIL_FMT:-0}" = "1" ]; then
      echo "Diff in src/lib.rs" >&2
      exit 1
    fi
    exit 0
    ;;
  *" clippy "*)
    if [ "${FAIL_CLIPPY:-0}" = "1" ]; then
      echo "clippy denied warnings" >&2
      exit 1
    fi
    echo "clippy ok"
    exit 0
    ;;
  *" --workspace "*)
    if [ "${FAIL_TEST:-0}" = "1" ]; then
      echo "test result: FAILED" >&2
      exit 1
    fi
    echo "test result: ok. 1 passed"
    exit 0
    ;;
  *" test "*)
    echo "running 1 test"
    echo "test result: ok. 1 passed; 0 failed"
    exit 0
    ;;
esac
echo "cargo stub unhandled: $*" >&2
exit 0
"#;

const PNPM_STUB: &str = r#"#!/bin/sh
printf 'pnpm %s\n' "$*" >> "${STUB_DIR}/invocations"
if [ "$1" = "install" ]; then
  count_file="${STUB_DIR}/install_count"
  n=0
  if [ -f "$count_file" ]; then
    n=$(cat "$count_file")
  fi
  n=$((n + 1))
  echo "$n" > "$count_file"
  if [ "${FAIL_INSTALL:-0}" = "1" ] && [ "$n" -ge 2 ]; then
    echo "pnpm install failed" >&2
    exit 1
  fi
  echo "Scope: all 7 workspace projects"
  echo "Packages: 7"
  echo "Done in 1.2s using 1 worker"
  echo "install stderr diagnostic" >&2
  exit 0
fi
if [ "${FAIL_BUILD:-0}" = "1" ] && [ "$1" = "run" ] && [ "$2" = "build" ]; then
  echo "pnpm run build failed" >&2
  exit 1
fi
echo "pnpm $* ok"
exit 0
"#;

struct CaptureFixture {
    _tmp: TempDir,
    root: PathBuf,
    stub_dir: PathBuf,
    scratch: PathBuf,
}

impl CaptureFixture {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("repo");
        let stub_dir = tmp.path().join("stub");
        let scratch = tmp.path().join("scratch");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(root.join("scripts")).unwrap();
        fs::create_dir_all(root.join("plans/modules")).unwrap();
        fs::create_dir_all(root.join("plans/archive/modules")).unwrap();
        fs::create_dir_all(root.join("packages/kindling")).unwrap();
        fs::create_dir_all(&stub_dir).unwrap();
        fs::create_dir_all(&scratch).unwrap();

        fs::copy(
            workspace_root().join("scripts/capture-release-evidence.sh"),
            root.join("scripts/capture-release-evidence.sh"),
        )
        .unwrap();
        write_exec(
            &root.join("scripts/sync-vendored-schema.sh"),
            "#!/bin/sh\necho 'vendored schema copies are up to date.'\n",
        );
        fs::write(
            root.join("plans/archive/modules/06-downstream-integration-surface.aps.md"),
            APS_SNIPPET,
        )
        .unwrap();
        fs::write(
            root.join("plans/modules/08-conversion-surface.aps.md"),
            APS_SNIPPET,
        )
        .unwrap();
        fs::write(root.join("tsconfig.base.json"), "{}\n").unwrap();
        fs::write(root.join("Cargo.toml"), "[workspace]\n").unwrap();
        fs::write(root.join("package.json"), "{}\n").unwrap();
        fs::write(root.join("CHANGELOG.md"), "# Changelog\n").unwrap();

        write_exec(&stub_dir.join("cargo"), CARGO_STUB);
        write_exec(&stub_dir.join("pnpm"), PNPM_STUB);
        write_exec(
            &stub_dir.join("node"),
            "#!/bin/sh\necho 'tsconfig clean'\nexit 0\n",
        );

        git(&root, &["init", "-q"]);
        git(&root, &["checkout", "-q", "-B", "main"]);
        fs::write(root.join("README.md"), "fixture\n").unwrap();
        git(&root, &["add", "README.md"]);
        git(
            &root,
            &[
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-q",
                "-m",
                "conversion surface",
            ],
        );

        Self {
            _tmp: tmp,
            root,
            stub_dir,
            scratch,
        }
    }

    fn run(&self, extra_env: &[(&str, &str)]) -> Output {
        let path = format!(
            "{}:{}",
            self.stub_dir.display(),
            std::env::var("PATH").unwrap()
        );
        let mut cmd = Command::new("bash");
        cmd.arg(self.root.join("scripts/capture-release-evidence.sh"))
            .current_dir(&self.root)
            .env("SCRATCH", &self.scratch)
            .env("PATH", &path)
            .env("STUB_DIR", &self.stub_dir)
            .env("FAIL_FMT", "0")
            .env("FAIL_CLIPPY", "0")
            .env("FAIL_TEST", "0")
            .env("FAIL_INSTALL", "0")
            .env("FAIL_BUILD", "0");
        for (key, value) in extra_env {
            cmd.env(key, value);
        }
        cmd.output().expect("run capture-release-evidence.sh")
    }

    fn read_scratch(&self, name: &str) -> String {
        fs::read_to_string(self.scratch.join(name)).unwrap_or_else(|e| {
            panic!("read {}: {e}", self.scratch.join(name).display());
        })
    }
}

#[test]
fn capture_succeeds_when_every_stubbed_check_passes() {
    let fx = CaptureFixture::new();
    let out = fx.run(&[]);
    assert!(
        out.status.success(),
        "expected success, got {:?}\n{}",
        out.status.code(),
        combined(&out)
    );
    let rust = fx.read_scratch("preflight-rust.txt");
    assert!(rust.contains("[fmt exit=0]"), "{rust}");
    assert!(rust.contains("[clippy exit=0]"), "{rust}");
    assert!(rust.contains("[test exit=0]"), "{rust}");
    assert!(rust.contains("[exit=0]"), "{rust}");
    let install = fx.read_scratch("pnpm-install-full.txt");
    assert!(
        install.contains("install stderr diagnostic"),
        "install stderr must be kept in the transcript:\n{install}"
    );
}

#[test]
fn capture_reports_fmt_failure_even_when_later_rust_checks_pass() {
    let fx = CaptureFixture::new();
    let out = fx.run(&[("FAIL_FMT", "1")]);
    assert!(
        !out.status.success(),
        "fmt failure must fail the script\n{}",
        combined(&out)
    );
    let rust = fx.read_scratch("preflight-rust.txt");
    assert!(rust.contains("[fmt exit=1]"), "{rust}");
    assert!(
        rust.contains("[clippy exit=0]"),
        "later checks must still be recorded:\n{rust}"
    );
    assert!(rust.contains("[test exit=0]"), "{rust}");
    assert!(rust.contains("[exit=1]"), "{rust}");
    let text = combined(&out);
    assert!(
        text.contains("Preflight commands failed") || text.contains("rust=1"),
        "{text}"
    );
}

#[test]
fn capture_reports_clippy_failure_even_when_later_tests_pass() {
    let fx = CaptureFixture::new();
    let out = fx.run(&[("FAIL_CLIPPY", "1")]);
    assert!(
        !out.status.success(),
        "clippy failure must fail the script\n{}",
        combined(&out)
    );
    let rust = fx.read_scratch("preflight-rust.txt");
    assert!(rust.contains("[clippy exit=1]"), "{rust}");
    assert!(rust.contains("[test exit=0]"), "{rust}");
    assert!(rust.contains("[exit=1]"), "{rust}");
}

#[test]
fn capture_reports_preflight_install_failure_even_when_later_pnpm_checks_pass() {
    let fx = CaptureFixture::new();
    let out = fx.run(&[("FAIL_INSTALL", "1")]);
    assert!(
        !out.status.success(),
        "preflight install failure must fail the script\n{}",
        combined(&out)
    );
    let npm = fx.read_scratch("preflight-npm.txt");
    assert!(npm.contains("[install exit=1]"), "{npm}");
    assert!(
        npm.contains("[build exit=0]"),
        "later pnpm phases must still be recorded:\n{npm}"
    );
    assert!(npm.contains("[exit=1]"), "{npm}");
    assert!(
        npm.contains("pnpm install failed"),
        "install diagnostics must be retained:\n{npm}"
    );
}

#[test]
fn capture_reports_build_failure_even_when_later_pnpm_checks_pass() {
    let fx = CaptureFixture::new();
    let out = fx.run(&[("FAIL_BUILD", "1")]);
    assert!(
        !out.status.success(),
        "build failure must fail the script\n{}",
        combined(&out)
    );
    let npm = fx.read_scratch("preflight-npm.txt");
    assert!(npm.contains("[build exit=1]"), "{npm}");
    assert!(npm.contains("[lint exit=0]"), "{npm}");
    assert!(npm.contains("[exit=1]"), "{npm}");
}

const EXPECTED_PUBLISH_CRATES: [&str; 8] = [
    "kindling-types",
    "kindling-store",
    "kindling-provider",
    "kindling-service",
    "kindling-server",
    "kindling-client",
    "kindling-runtime",
    "eddacraft-kindling",
];

fn cargo_stub(body: &str) -> String {
    format!("#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$CARGO_LOG\"\n{body}")
}

struct PublishRun {
    _tmp: TempDir,
    out: Output,
    cargo_calls: Vec<String>,
    sleep_calls: Vec<String>,
    node_calls: Vec<String>,
    /// `node` and `cargo` in the order publish.sh invoked them.
    order: Vec<String>,
}

/// The yanked-crate check passes (GH-584).
const YANK_CHECK_OK: &str = "printf 'check-yanked: ok\\n'\nexit 0\n";

fn run_publish(cargo_body: &str, extra_env: &[(&str, &str)]) -> PublishRun {
    run_publish_with(cargo_body, YANK_CHECK_OK, extra_env)
}

fn run_publish_with(cargo_body: &str, node_body: &str, extra_env: &[(&str, &str)]) -> PublishRun {
    let tmp = tempfile::tempdir().unwrap();
    let stub_dir = tmp.path().join("stub");
    fs::create_dir_all(&stub_dir).unwrap();
    let cargo_log = tmp.path().join("cargo.log");
    let sleep_log = tmp.path().join("sleep.log");
    let node_log = tmp.path().join("node.log");
    let order_log = tmp.path().join("order.log");
    write_exec(
        &stub_dir.join("cargo"),
        &cargo_stub(&format!(
            "printf 'cargo\\n' >> \"$ORDER_LOG\"\n{cargo_body}"
        )),
    );
    write_exec(
        &stub_dir.join("node"),
        &format!(
            "#!/bin/sh\nprintf 'node\\n' >> \"$ORDER_LOG\"\nprintf '%s\\n' \"$*\" >> \"$NODE_LOG\"\n{node_body}"
        ),
    );
    write_exec(
        &stub_dir.join("sleep"),
        "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$SLEEP_LOG\"\nexit 0\n",
    );
    let path = format!("{}:{}", stub_dir.display(), std::env::var("PATH").unwrap());
    let mut command = Command::new("sh");
    command
        .arg(workspace_root().join("scripts/publish.sh"))
        .env("PATH", path)
        .env("CARGO_LOG", &cargo_log)
        .env("SLEEP_LOG", &sleep_log)
        .env("NODE_LOG", &node_log)
        .env("ORDER_LOG", &order_log)
        .env("INDEX_WAIT", "0");
    if !extra_env.iter().any(|(key, _)| *key == "DRY_RUN") {
        command.env("DRY_RUN", "1");
    }
    for (key, value) in extra_env {
        command.env(key, value);
    }
    let out = command.output().expect("run publish.sh");
    let read_lines = |path: &Path| {
        fs::read_to_string(path)
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect::<Vec<_>>()
    };
    PublishRun {
        _tmp: tmp,
        out,
        cargo_calls: read_lines(&cargo_log),
        sleep_calls: read_lines(&sleep_log),
        node_calls: read_lines(&node_log),
        order: read_lines(&order_log),
    }
}

fn successful_cargo() -> String {
    "printf 'cargo ok\\n'\nexit 0\n".to_string()
}

#[test]
fn publish_workspace_covers_exactly_the_eight_publishable_crates() {
    let script = fs::read_to_string(workspace_root().join("scripts/publish.sh")).unwrap();
    let block = script
        .split("CRATES=\"\n")
        .nth(1)
        .and_then(|rest| rest.split("\n\"").next())
        .expect("CRATES block");
    let actual = block.split_whitespace().collect::<Vec<_>>();
    assert_eq!(actual, EXPECTED_PUBLISH_CRATES);
    assert!(
        script.contains("cargo publish --dry-run --workspace --exclude kindling-bench"),
        "{script}"
    );
    assert!(
        !script.contains("cargo publish --dry-run -p"),
        "per-crate dry-run must not be used: {script}"
    );
}

#[test]
fn publish_dry_run_is_one_workspace_invocation_without_sleep() {
    let run = run_publish(&successful_cargo(), &[]);
    assert!(
        run.out.status.success(),
        "expected success, got {:?}\n{}",
        run.out.status.code(),
        combined(&run.out)
    );
    assert_eq!(
        run.cargo_calls,
        vec!["publish --dry-run --workspace --exclude kindling-bench"]
    );
    assert!(run.sleep_calls.is_empty(), "{:?}", run.sleep_calls);
    let text = combined(&run.out);
    assert!(text.contains("done."), "{text}");
    assert!(!text.contains("publish -p"), "{text}");
}

#[test]
fn publish_dry_run_propagates_failed_to_select_version() {
    let body = "printf 'error: failed to select a version for the requirement `kindling-types = \"^0.5.0\"`\\n' >&2\nexit 101\n";
    let run = run_publish(body, &[]);
    assert_eq!(run.out.status.code(), Some(101), "{}", combined(&run.out));
    let text = combined(&run.out);
    assert!(text.contains("failed to select a version"), "{text}");
    assert!(!text.contains("done."), "{text}");
    assert_eq!(
        run.cargo_calls,
        vec!["publish --dry-run --workspace --exclude kindling-bench"]
    );
    assert!(run.sleep_calls.is_empty(), "{:?}", run.sleep_calls);
}

#[test]
fn publish_dry_run_propagates_missing_package_errors() {
    let body = "printf 'error: no matching package named `kindling-types` found\\n' >&2\nexit 1\n";
    let run = run_publish(body, &[]);
    assert!(!run.out.status.success(), "{}", combined(&run.out));
    let text = combined(&run.out);
    assert!(text.contains("no matching package"), "{text}");
    assert!(!text.contains("done."), "{text}");
}

#[test]
fn publish_dry_run_propagates_network_and_auth_errors() {
    let body =
        "printf 'error: failed to get successful HTTP response: 403 Forbidden\\n' >&2\nexit 1\n";
    let run = run_publish(body, &[]);
    assert!(!run.out.status.success(), "{}", combined(&run.out));
    let text = combined(&run.out);
    assert!(text.contains("403 Forbidden"), "{text}");
    assert!(!text.contains("done."), "{text}");
}

#[test]
fn publish_dry_run_propagates_arbitrary_real_failures() {
    let body = "printf 'error: simulated cargo failure\\n' >&2\nexit 42\n";
    let run = run_publish(body, &[]);
    assert_eq!(run.out.status.code(), Some(42), "{}", combined(&run.out));
    let text = combined(&run.out);
    assert!(text.contains("simulated cargo failure"), "{text}");
    assert!(!text.contains("done."), "{text}");
}

#[test]
fn real_publish_keeps_order_indexing_sleeps_and_no_workspace_shortcut() {
    let run = run_publish(
        &successful_cargo(),
        &[("DRY_RUN", "0"), ("INDEX_WAIT", "7")],
    );
    assert!(
        run.out.status.success(),
        "expected success, got {:?}\n{}",
        run.out.status.code(),
        combined(&run.out)
    );
    let expected = EXPECTED_PUBLISH_CRATES
        .iter()
        .map(|crate_name| format!("publish -p {crate_name}"))
        .collect::<Vec<_>>();
    assert_eq!(run.cargo_calls, expected);
    assert_eq!(run.sleep_calls, vec!["7"; 8]);
    assert!(combined(&run.out).contains("done."));
}

#[test]
fn real_publish_stops_at_the_failed_crate_without_later_sleeps() {
    let body = r#"case "$*" in
  *"publish -p kindling-service"*)
    printf 'error: simulated publish failure\n' >&2
    exit 42
    ;;
esac
printf 'cargo ok\n'
exit 0
"#;
    let run = run_publish(body, &[("DRY_RUN", "0"), ("INDEX_WAIT", "7")]);
    assert_eq!(run.out.status.code(), Some(42), "{}", combined(&run.out));
    assert_eq!(
        run.cargo_calls,
        vec![
            "publish -p kindling-types",
            "publish -p kindling-store",
            "publish -p kindling-provider",
            "publish -p kindling-service",
        ]
    );
    assert_eq!(run.sleep_calls, vec!["7", "7", "7"]);
    let text = combined(&run.out);
    assert!(text.contains("simulated publish failure"), "{text}");
    assert!(!text.contains("done."), "{text}");
}

#[test]
fn real_publish_rerun_after_failure_restarts_from_first_crate() {
    // A failed real publish has no checkpoint or skip state. A second
    // invocation starts again at kindling-types; the maintainer must resume
    // manually from the failed crate instead of expecting a rerun to skip
    // crates that are already on crates.io.
    let failing = r#"case "$*" in
  *"publish -p kindling-service"*)
    printf 'error: simulated publish failure\n' >&2
    exit 42
    ;;
esac
printf 'cargo ok\n'
exit 0
"#;
    let first = run_publish(failing, &[("DRY_RUN", "0"), ("INDEX_WAIT", "0")]);
    assert_eq!(first.out.status.code(), Some(42));
    let second = run_publish(
        &successful_cargo(),
        &[("DRY_RUN", "0"), ("INDEX_WAIT", "0")],
    );
    assert!(second.out.status.success(), "{}", combined(&second.out));
    let expected = EXPECTED_PUBLISH_CRATES
        .iter()
        .map(|crate_name| format!("publish -p {crate_name}"))
        .collect::<Vec<_>>();
    assert_eq!(second.cargo_calls, expected);
    assert!(combined(&second.out).contains("done."));
}

// GH-584: publish.sh refuses to publish while Cargo.lock pins a yanked
// crates.io version. The check itself is tested in scripts/test_check_yanked.mjs.

fn expected_yank_check_call() -> String {
    let root = workspace_root();
    format!(
        "{} --lockfile {}",
        root.join("scripts/check-yanked.mjs").display(),
        root.join("Cargo.lock").display()
    )
}

const YANK_CHECK_FAILS: &str = "printf 'yanked: pin-project-lite 0.2.17\\n' >&2\nexit 1\n";

#[test]
fn publish_dry_run_checks_for_yanked_crates_before_cargo() {
    let run = run_publish(&successful_cargo(), &[]);
    assert!(run.out.status.success(), "{}", combined(&run.out));
    assert_eq!(run.node_calls, vec![expected_yank_check_call()]);
    assert_eq!(run.order, vec!["node", "cargo"]);
}

#[test]
fn real_publish_checks_for_yanked_crates_before_the_first_crate() {
    let run = run_publish(&successful_cargo(), &[("DRY_RUN", "0")]);
    assert!(run.out.status.success(), "{}", combined(&run.out));
    assert_eq!(run.node_calls, vec![expected_yank_check_call()]);
    assert_eq!(run.order.first().map(String::as_str), Some("node"));
    assert_eq!(run.order.iter().filter(|c| *c == "node").count(), 1);
}

#[test]
fn a_yanked_crate_stops_the_dry_run_before_cargo() {
    let run = run_publish_with(&successful_cargo(), YANK_CHECK_FAILS, &[]);
    assert_eq!(run.out.status.code(), Some(1), "{}", combined(&run.out));
    assert!(run.cargo_calls.is_empty(), "{:?}", run.cargo_calls);
    let text = combined(&run.out);
    assert!(text.contains("yanked: pin-project-lite 0.2.17"), "{text}");
    assert!(!text.contains("done."), "{text}");
}

#[test]
fn a_yanked_crate_stops_the_real_publish_before_any_crate_or_sleep() {
    let run = run_publish_with(&successful_cargo(), YANK_CHECK_FAILS, &[("DRY_RUN", "0")]);
    assert_eq!(run.out.status.code(), Some(1), "{}", combined(&run.out));
    assert!(run.cargo_calls.is_empty(), "{:?}", run.cargo_calls);
    assert!(run.sleep_calls.is_empty(), "{:?}", run.sleep_calls);
}

#[test]
fn an_unconfirmed_yank_check_also_stops_publishing() {
    let body = "printf 'check-yanked: could not confirm 1 version(s).\\n' >&2\nexit 2\n";
    let run = run_publish_with(&successful_cargo(), body, &[("DRY_RUN", "0")]);
    assert_eq!(run.out.status.code(), Some(2), "{}", combined(&run.out));
    assert!(run.cargo_calls.is_empty(), "{:?}", run.cargo_calls);
}
