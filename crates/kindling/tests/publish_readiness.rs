//! KINTEG-001 publish-readiness checks: workspace version lockstep, spool
//! feature wiring, docs.rs metadata, and documentation that the spool ships
//! inside `kindling-client` (no standalone spool crate).

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const WORKSPACE_VERSION: &str = "0.4.1";
const CRATES: &[&str] = &[
    "kindling-types",
    "kindling-store",
    "kindling-provider",
    "kindling-service",
    "kindling-server",
    "kindling-client",
    "kindling-runtime",
    "kindling",
];

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .expect("workspace root")
        .to_path_buf()
}

fn read(path: impl AsRef<Path>) -> String {
    fs::read_to_string(path.as_ref()).unwrap_or_else(|e| {
        panic!("read {}: {e}", path.as_ref().display());
    })
}

/// Build the legacy standalone-crate name without embedding it as a source literal.
fn legacy_standalone_spool_crate() -> String {
    ["kindling", "spool"].join("-")
}

#[test]
fn workspace_version_matches_the_release_pin() {
    let root = workspace_root();
    let workspace_toml = read(root.join("Cargo.toml"));
    assert!(
        workspace_toml.contains(&format!("version = \"{WORKSPACE_VERSION}\"")),
        "workspace.package.version must be {WORKSPACE_VERSION}"
    );
}

#[test]
fn all_workspace_crates_use_workspace_version_and_pins() {
    let root = workspace_root();
    for crate_dir in CRATES {
        let manifest = read(root.join("crates").join(crate_dir).join("Cargo.toml"));
        assert!(
            manifest.contains("version.workspace = true"),
            "{crate_dir} must use version.workspace = true"
        );
    }

    let metadata = cargo_metadata(&root);
    let packages = metadata["packages"].as_array().expect("packages array");
    let published: BTreeSet<&str> = packages
        .iter()
        .filter(|p| is_published(p))
        .filter_map(|p| p["name"].as_str())
        .collect();
    let expected: BTreeSet<&str> = CRATES
        .iter()
        .map(|dir| match *dir {
            "kindling" => "eddacraft-kindling",
            other => other,
        })
        .collect();
    assert_eq!(
        published, expected,
        "the published workspace crates must be exactly the release set"
    );
    for package in packages.iter().filter(|p| is_published(p)) {
        assert_eq!(
            package["version"].as_str(),
            Some(WORKSPACE_VERSION),
            "{} must be published at {WORKSPACE_VERSION}",
            package["name"]
        );
    }

    let (checked, stale) = stale_intra_workspace_pins(&metadata, WORKSPACE_VERSION);
    assert!(
        checked > 0,
        "cargo metadata must report intra-workspace dependencies to check"
    );
    assert!(
        stale.is_empty(),
        "every intra-workspace dependency must be pinned at {WORKSPACE_VERSION}:\n{}",
        stale.join("\n")
    );
}

/// `cargo metadata --no-deps` for the workspace: every member, with each
/// declared dependency's own version requirement and path.
fn cargo_metadata(root: &Path) -> serde_json::Value {
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let output = Command::new(cargo)
        .args([
            "metadata",
            "--no-deps",
            "--format-version",
            "1",
            "--offline",
        ])
        .arg("--manifest-path")
        .arg(root.join("Cargo.toml"))
        .output()
        .expect("run cargo metadata");
    assert!(
        output.status.success(),
        "cargo metadata failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("cargo metadata emits JSON")
}

/// `publish = false` appears in metadata as an empty registry list.
fn is_published(package: &serde_json::Value) -> bool {
    !package["publish"].as_array().is_some_and(Vec::is_empty)
}

/// Check every dependency of a published crate on another workspace crate,
/// reading its declared version requirement from `cargo metadata --no-deps`
/// output. Returns how many dependencies were checked and those whose
/// requirement is not `^{expected}`. A path dependency with no version
/// reports `*`; one with no path is checked too, since it would resolve to
/// a registry release of the workspace crate.
fn stale_intra_workspace_pins(
    metadata: &serde_json::Value,
    expected: &str,
) -> (usize, Vec<String>) {
    let packages = metadata["packages"].as_array().expect("packages array");
    let workspace: BTreeSet<&str> = packages.iter().filter_map(|p| p["name"].as_str()).collect();
    let want = format!("^{expected}");
    let mut checked = 0;
    let mut stale = Vec::new();
    for package in packages.iter().filter(|p| is_published(p)) {
        let name = package["name"].as_str().unwrap_or("?");
        for dep in package["dependencies"].as_array().into_iter().flatten() {
            let dep_name = dep["name"].as_str().unwrap_or("?");
            if !workspace.contains(dep_name) {
                continue;
            }
            checked += 1;
            let req = dep["req"].as_str().unwrap_or("");
            if req != want {
                let kind = dep["kind"].as_str().unwrap_or("normal");
                stale.push(format!(
                    "{name} -> {dep_name} ({kind}) has `{req}`, expected `{want}`"
                ));
            }
        }
    }
    (checked, stale)
}

#[test]
fn stale_pin_check_reads_each_dependency_not_the_whole_manifest() {
    // `a` pins `b` correctly and `c` at an old version. Its manifest still
    // contains `version = "0.4.1"`, which the old substring check accepted.
    // `b` names workspace crate `c` without a path, which is checked too.
    let metadata = serde_json::json!({
        "packages": [
            {"name": "a", "publish": null, "dependencies": [
                {"name": "b", "kind": null, "req": "^0.4.1", "path": "/ws/crates/b"},
                {"name": "c", "kind": null, "req": "^0.4.0", "path": "/ws/crates/c"},
                {"name": "d", "kind": "dev", "req": "*", "path": "/ws/crates/d"},
                {"name": "serde", "kind": null, "req": "^1"}
            ]},
            {"name": "b", "publish": null, "dependencies": [
                {"name": "c", "kind": "build", "req": "^0.3.0"}
            ]},
            {"name": "c", "publish": null, "dependencies": []},
            {"name": "d", "publish": null, "dependencies": []},
            {"name": "private", "publish": [], "dependencies": [
                {"name": "b", "kind": null, "req": "*", "path": "/ws/crates/b"}
            ]}
        ]
    });
    assert_eq!(
        stale_intra_workspace_pins(&metadata, "0.4.1"),
        (
            4,
            vec![
                "a -> c (normal) has `^0.4.0`, expected `^0.4.1`".to_string(),
                "a -> d (dev) has `*`, expected `^0.4.1`".to_string(),
                "b -> c (build) has `^0.3.0`, expected `^0.4.1`".to_string(),
            ]
        )
    );
}

#[test]
fn kindling_client_ships_spool_feature_with_docs_rs_all_features() {
    let root = workspace_root();
    let manifest = read(root.join("crates/kindling-client/Cargo.toml"));
    assert!(
        manifest.contains("spool = ["),
        "kindling-client must declare the spool feature"
    );
    let docs_section = manifest
        .split("[package.metadata.docs.rs]")
        .nth(1)
        .expect("kindling-client must have [package.metadata.docs.rs]");
    assert!(
        docs_section.contains("all-features = true"),
        "docs.rs must build with all-features = true so SpooledClient appears"
    );
}

#[test]
fn spool_module_lives_only_under_kindling_client() {
    let root = workspace_root();
    let legacy = legacy_standalone_spool_crate();
    assert!(
        !root.join("crates").join(&legacy).exists(),
        "no standalone spool crate directory must exist"
    );
    let members: Vec<_> = fs::read_dir(root.join("crates"))
        .expect("crates dir")
        .filter_map(Result::ok)
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(members.len(), 9, "workspace must have exactly nine crates");
    assert!(members.contains(&"kindling-client".to_string()));
    assert!(members.contains(&"kindling-runtime".to_string()));
    assert!(members.contains(&"kindling-bench".to_string()));
    let benchmark_manifest = read(root.join("crates/kindling-bench/Cargo.toml"));
    assert!(
        benchmark_manifest.contains("publish = false"),
        "kindling-bench must remain a private workspace-only crate"
    );
    assert!(
        root.join("crates/kindling-client/src/spool.rs").is_file(),
        "spool.rs must live under kindling-client"
    );
}

#[test]
fn engineering_history_and_client_readme_note_spool_inside_client() {
    let root = workspace_root();
    // The `SpooledClient` is an implementation detail, so after the CHANGELOG /
    // ENGINEERING-HISTORY split it lives in ENGINEERING-HISTORY.md; CHANGELOG.md
    // keeps the user-facing summary ("durable observation spooling").
    let history = read(root.join("ENGINEERING-HISTORY.md"));
    let section = history
        .split("## [0.2.0]")
        .nth(1)
        .expect("ENGINEERING-HISTORY must have a [0.2.0] section");
    assert!(
        section.contains("SpooledClient") && section.contains("kindling-client"),
        "ENGINEERING-HISTORY [0.2.0] must describe SpooledClient on kindling-client"
    );
    let section_flat: String = section.split_whitespace().collect::<Vec<_>>().join(" ");
    let legacy = legacy_standalone_spool_crate();
    assert!(
        section_flat.contains("no standalone")
            && section_flat.contains(&legacy)
            && section_flat.contains("crate"),
        "ENGINEERING-HISTORY must state there is no standalone spool crate"
    );

    let readme = read(root.join("crates/kindling-client/README.md"));
    assert!(
        readme.contains("features = [\"spool\"]") || readme.contains("features = ['spool']"),
        "kindling-client README must document the spool feature flag"
    );
    assert!(
        readme.contains("no standalone") && readme.contains(&legacy) && readme.contains("crate"),
        "kindling-client README must state there is no standalone spool crate"
    );
}

#[test]
fn cargo_package_lists_core_files_for_every_crate() {
    let root = workspace_root();
    for crate_dir in CRATES {
        let package_name = if *crate_dir == "kindling" {
            "eddacraft-kindling"
        } else {
            crate_dir
        };
        let out = Command::new("cargo")
            .args(["package", "--list", "--allow-dirty", "-p", package_name])
            .current_dir(&root)
            .output()
            .expect("cargo package --list");
        assert!(
            out.status.success(),
            "cargo package --list -p {package_name} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let listing = String::from_utf8_lossy(&out.stdout);
        assert!(
            listing.contains("Cargo.toml"),
            "{package_name} package missing Cargo.toml"
        );
        assert!(
            listing.contains("README.md"),
            "{package_name} package missing README.md"
        );
        if *crate_dir == "kindling-store" {
            assert!(
                listing.contains("schema/schema.sql"),
                "kindling-store package must include vendored schema/schema.sql"
            );
        }
    }
}
