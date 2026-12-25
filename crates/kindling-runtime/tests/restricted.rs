//! Public contract for the opt-in, local-only embedded profile.
#![cfg(feature = "restricted")]
use kindling_runtime::{
    GenericEvent, GenericEventLookup, GenericEventOptions, RestrictedRuntime, RestrictedScope,
};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

const FIRST: RestrictedScope = RestrictedScope::Pair {
    repository: [1; 16],
    worktree: [2; 16],
};
const SECOND: RestrictedScope = RestrictedScope::Pair {
    repository: [1; 16],
    worktree: [3; 16],
};

fn registered(scope: RestrictedScope) -> Option<String> {
    match scope {
        FIRST => Some("example:one".into()),
        SECOND => Some("example:two".into()),
        _ => None,
    }
}

fn event() -> GenericEvent {
    GenericEvent {
        envelope_version: 1,
        schema_name: "example.audit".into(),
        schema_version: 1,
        key: "same-key".into(),
        scope_ids: Default::default(),
        payload: b"{}".to_vec(),
    }
}

fn private_home() -> tempfile::TempDir {
    let home = tempfile::tempdir().unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(home.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    home
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn another_process_attaches_without_an_executable_and_cannot_stop_the_owner() {
    const CHILD_HOME: &str = "KINDLING_TEST_RESTRICTED_CHILD_HOME";
    if let Some(path) = std::env::var_os(CHILD_HOME) {
        let attached = RestrictedRuntime::start(std::path::Path::new(&path), FIRST, registered)
            .await
            .unwrap();
        assert!(!attached.owns_daemon());
        attached
            .append_generic_event(&event(), &GenericEventOptions::default())
            .await
            .unwrap();
        attached.shutdown().await.unwrap();
        return;
    }
    let dir = private_home();
    let owner = RestrictedRuntime::start(dir.path(), FIRST, registered)
        .await
        .unwrap();
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .arg("--exact")
        .arg("another_process_attaches_without_an_executable_and_cannot_stop_the_owner")
        .env(CHILD_HOME, dir.path())
        .env("KINDLING_BIN", dir.path().join("no-such-binary"))
        .status()
        .unwrap();
    assert!(status.success());
    assert!(matches!(
        owner
            .lookup_generic_event("example.audit", "same-key", &GenericEventOptions::default())
            .await
            .unwrap(),
        GenericEventLookup::Found { .. }
    ));
    owner.shutdown().await.unwrap();
}

#[tokio::test]
async fn profile_and_pair_have_disjoint_stores_even_when_the_host_reuses_a_label() {
    let dir = private_home();
    let policy = |_| Some("shared-label".to_owned());
    let pair = RestrictedRuntime::start(dir.path(), FIRST, policy)
        .await
        .unwrap();
    let profile = RestrictedRuntime::start(dir.path(), RestrictedScope::Profile, policy)
        .await
        .unwrap();
    let opts = GenericEventOptions::default();
    profile.append_generic_event(&event(), &opts).await.unwrap();
    assert_eq!(
        pair.lookup_generic_event("example.audit", "same-key", &opts)
            .await
            .unwrap(),
        GenericEventLookup::NotFound
    );
    profile.shutdown().await.unwrap();
    pair.shutdown().await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn refuses_a_shared_home_or_non_socket_rendezvous() {
    use std::os::unix::fs::PermissionsExt;
    let dir = private_home();
    let home = dir.path();
    std::fs::set_permissions(home, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(RestrictedRuntime::start(home, FIRST, registered)
        .await
        .is_err());
    assert!(!home.join("restricted.pid").exists());
    std::fs::set_permissions(home, std::fs::Permissions::from_mode(0o700)).unwrap();
    let path = home.join("restricted.sock");
    std::fs::write(&path, b"keep").unwrap();
    assert!(RestrictedRuntime::start(home, FIRST, registered)
        .await
        .is_err());
    assert_eq!(std::fs::read(path).unwrap(), b"keep");
}

#[tokio::test]
async fn starts_attaches_and_preserves_only_the_registered_scope_across_restart() {
    let dir = private_home();
    let home = dir.path();
    let owner = RestrictedRuntime::start(home, FIRST, registered)
        .await
        .unwrap();
    assert!(owner.owns_daemon());
    assert!(!home.join("kindling.port").exists());
    assert!(!home.join("kindling.sock").exists());
    let attached = RestrictedRuntime::start(home, SECOND, registered)
        .await
        .unwrap();
    assert!(!attached.owns_daemon());
    let opts = GenericEventOptions::default();
    let row = event();
    let receipt = owner.append_generic_event(&row, &opts).await.unwrap();
    assert_eq!(receipt.scope.project_id, owner.project_id());
    assert_eq!(
        attached
            .lookup_generic_event(&row.schema_name, &row.key, &opts)
            .await
            .unwrap(),
        GenericEventLookup::NotFound
    );
    let other = attached.append_generic_event(&row, &opts).await.unwrap();
    assert_ne!(other.scope.project_id, receipt.scope.project_id);
    attached.shutdown().await.unwrap();
    assert_eq!(
        owner.append_generic_event(&row, &opts).await.unwrap(),
        receipt
    );
    owner.shutdown().await.unwrap();
    let restarted = RestrictedRuntime::start(home, FIRST, registered)
        .await
        .unwrap();
    assert!(restarted.owns_daemon());
    assert_eq!(
        restarted
            .lookup_generic_event(&row.schema_name, &row.key, &opts)
            .await
            .unwrap(),
        GenericEventLookup::Found {
            receipt,
            payload: row.payload
        }
    );
    restarted.shutdown().await.unwrap();
}

#[tokio::test]
async fn daemon_registry_controls_attach_and_revocation_before_data_is_sent() {
    let dir = private_home();
    let home = dir.path();
    let allowed = Arc::new(AtomicBool::new(true));
    let live = allowed.clone();
    let owner = RestrictedRuntime::start(home, FIRST, move |scope| {
        if live.load(Ordering::SeqCst) && scope == FIRST {
            registered(scope)
        } else {
            None
        }
    })
    .await
    .unwrap();
    assert!(RestrictedRuntime::start(home, SECOND, registered)
        .await
        .is_err());
    assert!(
        RestrictedRuntime::start(home, FIRST, |_| Some("example:two".into()))
            .await
            .is_err()
    );
    assert!(
        RestrictedRuntime::start(home, RestrictedScope::Profile, |_| Some(
            "example:one".into()
        ))
        .await
        .is_err()
    );
    let attached = RestrictedRuntime::start(home, FIRST, registered)
        .await
        .unwrap();
    allowed.store(false, Ordering::SeqCst);
    let opts = GenericEventOptions::default();
    let row = event();
    assert!(attached.append_generic_event(&row, &opts).await.is_err());
    assert!(attached
        .lookup_generic_event(&row.schema_name, &row.key, &opts)
        .await
        .is_err());
    allowed.store(true, Ordering::SeqCst);
    assert_eq!(
        owner
            .lookup_generic_event(&row.schema_name, &row.key, &opts)
            .await
            .unwrap(),
        GenericEventLookup::NotFound
    );
    owner.shutdown().await.unwrap();
    assert!(attached.append_generic_event(&row, &opts).await.is_err());
    attached.shutdown().await.unwrap();
}
