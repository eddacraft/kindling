//! Golden tests pinning today's Claude Code hook output, so the multi-agent
//! hook changes (CODEX-002's `--agent` selector and CODEX-003's `agentId`
//! tagging) cannot silently alter what Claude Code sees or what dispatch
//! stores.
//!
//! [`crate::capture_mapping`] pins `map_capture` against the Node adapter and
//! [`crate::parity`] pins the export bundle. Neither pins the SessionStart
//! reply the daemon assembles, nor the observation row a capture hook actually
//! stores through the daemon. These goldens close that gap.
//!
//! Determinism: the daemon runs as a child process under `TZ=UTC`, so
//! `kindling-server`'s `toLocaleString`-parity timestamps render in a fixed
//! zone, and every seeded row carries a fixed `ts` and `id`. No normalization
//! is needed; the goldens are byte-for-byte.

use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use kindling_client::{Client, ClientConfig, CloseCapsuleBody, Spawner};
use kindling_types::{CapsuleType, ObservationInput, ObservationKind, ScopeIds};
use serde_json::{json, Value};
use tempfile::TempDir;

/// The project root every test routes on, mirroring `e2e.rs`.
const REPO_ROOT: &str = "/tmp/kindling-hook-golden/repo";
/// A fixed epoch (2023-11-14T22:13:20Z) so the seeded timestamp is stable.
const SEED_TS: i64 = 1_700_000_000_000;
/// The deterministic hook id for `claude-code:sess-golden:toolu_123`
/// (UUIDv5 under `KINDLING_HOOK_NAMESPACE`); see `hook/mapping.rs`.
const GOLDEN_TOOL_ID: &str = "4856c908-ad1c-5db5-a574-5dc617fc79d5";

/// A `kindling serve` child under `TZ=UTC`, rooted at a temp kindling home.
struct Daemon {
    socket_path: PathBuf,
    kindling_home: PathBuf,
    _home: TempDir,
    child: Child,
}

impl Daemon {
    fn start() -> Self {
        let home = tempfile::tempdir().unwrap();
        let kindling_home = home.path().to_path_buf();
        let socket_path = kindling_home.join("k.sock");
        let child = Command::new(env!("CARGO_BIN_EXE_kindling"))
            .arg("serve")
            .arg("--socket")
            .arg(&socket_path)
            .arg("--kindling-home")
            .arg(&kindling_home)
            .arg("--idle-timeout")
            .arg("3600")
            .env("TZ", "UTC")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn kindling serve");

        // Wait for the daemon to bind its socket.
        for _ in 0..400 {
            if socket_path.exists() {
                return Self {
                    socket_path,
                    kindling_home,
                    _home: home,
                    child,
                };
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        // Reap the child before panicking so a hung daemon cannot leak.
        let mut child = child;
        let _ = child.kill();
        let _ = child.wait();
        panic!("daemon never bound its socket");
    }

    /// A client routed at this daemon that refuses to spawn a second one.
    fn client(&self) -> Client {
        let mut config = ClientConfig::defaults().expect("client config");
        config.socket_path = self.socket_path.clone();
        config.project_root = REPO_ROOT.to_string();
        config.spawn =
            Spawner::custom(|| Err(std::io::Error::other("golden test: never spawn a daemon")));
        Client::with_config(config)
    }

    /// Open the project DB the daemon routed to for `REPO_ROOT`.
    fn open_store(&self) -> kindling_store::SqliteKindlingStore {
        let path = kindling_store::project_db_path(&self.kindling_home, REPO_ROOT);
        kindling_store::SqliteKindlingStore::open(&path).expect("open project db")
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn hook_input(session: &str, source: Option<&str>) -> kindling::hook::HookInput {
    kindling::hook::HookInput {
        session_id: Some(session.to_string()),
        cwd: REPO_ROOT.to_string(),
        source: source.map(str::to_string),
        ..kindling::hook::HookInput::default()
    }
}

/// Dispatch SessionStart and return the daemon-assembled `additionalContext`.
async fn session_start_markdown(client: &Client, source: Option<&str>) -> String {
    let output = kindling::hook::dispatch(
        kindling::hook::HookType::SessionStart,
        &hook_input("sess-golden", source),
        client,
    )
    .await
    .expect("session-start dispatches");
    let envelope: Value = serde_json::from_str(output.as_deref().unwrap_or("null"))
        .expect("session-start reply JSON");
    assert_eq!(envelope["continue"], json!(true));
    assert_eq!(
        envelope["hookSpecificOutput"]["hookEventName"],
        json!("SessionStart")
    );
    envelope["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .expect("additionalContext string")
        .to_string()
}

/// Seed one recent observation (fixed `ts`/`id`) and one closed session
/// capsule holding a fixed summary, so the reply has both recent activity and
/// a summary for the `compact`/`resume` sources.
async fn seed(client: &Client) {
    client
        .append_observation(
            ObservationInput {
                id: Some("seed-obs-1".to_string()),
                kind: ObservationKind::Command,
                content: "echo hello".to_string(),
                provenance: None,
                ts: Some(SEED_TS),
                scope_ids: ScopeIds::default(),
                redacted: None,
            },
            None,
            None,
        )
        .await
        .expect("seed observation");

    let capsule = client
        .open_capsule(
            CapsuleType::Session,
            kindling_types::CLAUDE_CODE_SESSION_INTENT,
            ScopeIds {
                session_id: Some("prior".to_string()),
                ..Default::default()
            },
            None,
        )
        .await
        .expect("open seed capsule");
    // Attach one observation so the capsule is not empty when it closes with a
    // summary (an empty capsule may not produce a retrievable summary).
    client
        .append_observation(
            ObservationInput {
                id: Some("seed-obs-2".to_string()),
                kind: ObservationKind::Message,
                content: "did the prior thing".to_string(),
                provenance: None,
                ts: Some(SEED_TS + 1000),
                scope_ids: ScopeIds {
                    session_id: Some("prior".to_string()),
                    ..Default::default()
                },
                redacted: None,
            },
            Some(capsule.id.clone()),
            None,
        )
        .await
        .expect("seed capsule observation");
    client
        .close_capsule(
            &capsule.id,
            CloseCapsuleBody {
                generate_summary: Some(true),
                summary_content: Some("Golden summary line.".to_string()),
                confidence: None,
            },
        )
        .await
        .expect("close seed capsule with a fixed summary");
}

/// The SessionStart reply is byte-stable for every `source`: the same block for
/// a plain (or unknown) source, and the same block plus `## Session Summary`
/// for `compact` and `resume`.
#[tokio::test]
async fn session_start_reply_is_stable_for_each_source() {
    let daemon = Daemon::start();
    let client = daemon.client();
    seed(&client).await;

    let plain = session_start_markdown(&client, None).await;
    let startup = session_start_markdown(&client, Some("startup")).await;
    let compact = session_start_markdown(&client, Some("compact")).await;
    let resume = session_start_markdown(&client, Some("resume")).await;

    // Recent activity lists the two seeded observations, newest first
    // (`seed-obs-2` at SEED_TS + 1 before `seed-obs-1` at SEED_TS).
    let expected_plain = "\
# Prior Context (from Kindling)

The following is prior session context for this project:
## Recent Activity
- [11/14/2023, 10:13:21 PM] message: did the prior thing
- [11/14/2023, 10:13:20 PM] command: echo hello";
    assert_eq!(plain, expected_plain);
    assert_eq!(startup, expected_plain, "unknown/plain sources match");

    let expected_with_summary =
        format!("{expected_plain}\n## Session Summary\nGolden summary line.");
    assert_eq!(compact, expected_with_summary);
    assert_eq!(resume, expected_with_summary);

    // The session capsule `session-start` opened carries the default agent's
    // `agentId` (CODEX-003). SessionStart injection is not filtered by it.
    let store = daemon.open_store();
    let capsule = store
        .get_open_capsule_for_session("sess-golden")
        .expect("query open capsule")
        .expect("session-start opened the capsule");
    assert_eq!(capsule.scope_ids.agent_id.as_deref(), Some("claude"));
}

/// A capture hook dispatched through the daemon stores the deterministic
/// `UUIDv5` tool-event id and the project/session scope, now extended with the
/// default agent's `agentId` (CODEX-003) rather than replacing either.
#[tokio::test]
async fn stored_observation_id_and_scope_are_stable() {
    let daemon = Daemon::start();
    let client = daemon.client();

    let input = kindling::hook::HookInput {
        session_id: Some("sess-golden".to_string()),
        cwd: REPO_ROOT.to_string(),
        tool_name: Some("Bash".to_string()),
        tool_input: Some(json!({ "command": "cargo test" })),
        tool_use_id: Some("toolu_123".to_string()),
        tool_result: Some(json!({ "exitCode": 0 })),
        ..kindling::hook::HookInput::default()
    };
    let output = kindling::hook::dispatch(kindling::hook::HookType::PostToolUse, &input, &client)
        .await
        .expect("post-tool-use dispatches");
    assert!(output.is_none(), "capture hook prints nothing");

    let store = daemon.open_store();
    let obs = store
        .query_observations(None, None, None, 50)
        .expect("query observations");
    assert_eq!(obs.len(), 1, "exactly one observation: {obs:?}");
    assert_eq!(obs[0].id, GOLDEN_TOOL_ID);
    assert_eq!(obs[0].scope_ids.session_id.as_deref(), Some("sess-golden"));
    assert_eq!(obs[0].scope_ids.repo_id.as_deref(), Some(REPO_ROOT));
    assert_eq!(obs[0].scope_ids.agent_id.as_deref(), Some("claude"));
    assert_eq!(obs[0].kind, ObservationKind::Command);
}
