<!-- Archived: 2026-12-14 | Reason: Post-publish verification receipt for KINTEG-015e (v0.5.0); completed delivery is indexed in completed.aps.md. -->

# Post-publish: KINTEG-015e crates.io keyed round-trip

- **Observed:** 2026-12-14 (UTC)
- **Release:** [v0.5.0](https://github.com/eddacraft/kindling/releases/tag/v0.5.0), tag `b5e6df7999e1cf7c013973ffff02c539531740ff`
- **Item:** KINTEG-015e, acceptance "a clean install from crates.io repeats the keyed commit, restart and lookup round-trip"
- **Result:** pass

This is the post-publish receipt the [release runbook](../../../../docs/guides/release-runbook.md)
describes, separate from the pre-publish packaged round-trip. It covers the
crates.io channel only. The `install.sh`, Homebrew and VSIX clean-install
checks belong to PORT-010/014/015 and C0/C2/C12 and are not recorded here.

## Environment

- Host: herdr (Linux 6.17 x86_64). The kindling home and project database were
  on a local ext4 disk. The release binaries were built by `release.yml`, and
  herdr did not publish the crates: it holds no crates.io credentials. herdr did
  run the earlier pre-publish packaged check (`cargo package` and a
  `[patch.crates-io]` round-trip, 2026-12-07, at an earlier candidate commit,
  under `/srv/media01/kindling/pkg-050` and `roundtrip-050`). Nothing from that
  run was used here: every crate came from crates.io through a clean
  `CARGO_HOME`, and every downloaded crate names the release commit.
- Clean `CARGO_HOME` created for this check, so every crate was downloaded from
  crates.io. No workspace paths, `[patch]`, local registry or shared compiler
  cache (`RUSTC_WRAPPER` empty). Toolchain 1.100.1, the repository pin.
- `cargo install eddacraft-kindling --version =0.5.0 --locked` supplied the
  daemon, `kindling 0.5.0`. The scratch crate depends on
  `kindling-client = "=0.5.0"` from crates.io.

## Crate receipts

Channel: crates.io. Each published checksum was read from the crates.io API and
compared with the checksum cargo recorded in `Cargo.lock` or, for the two crates
the round-trip does not depend on, with the sha256 of the downloaded `.crate`
file. Every crate's `.cargo_vcs_info.json` names the release commit
`b5e6df7999e1cf7c013973ffff02c539531740ff`. All eight are 0.5.0, not
pre-releases and not yanked; the GitHub Release is neither a draft nor a
pre-release.

| Crate                                                                   | Version | crates.io sha256                                                   | Local check                   | Packaged from (`.cargo_vcs_info.json`) | Observed (UTC)       | Result |
| ----------------------------------------------------------------------- | ------- | ------------------------------------------------------------------ | ----------------------------- | -------------------------------------- | -------------------- | ------ |
| [eddacraft-kindling](https://crates.io/crates/eddacraft-kindling/0.5.0) | 0.5.0   | `25c3af9027a1703bccb28bc39b1f7754437a6fb4794663694a99426022491b85` | sha256 of downloaded `.crate` | `b5e6df7`                              | 2026-12-14T01:30:18Z | match  |
| [kindling-client](https://crates.io/crates/kindling-client/0.5.0)       | 0.5.0   | `d61227314ec597faedf61a5645f962022a2de562590be03528677f52e71b852d` | `Cargo.lock` checksum         | `b5e6df7`                              | 2026-12-14T01:30:19Z | match  |
| [kindling-runtime](https://crates.io/crates/kindling-runtime/0.5.0)     | 0.5.0   | `dc9f1649dc4a6896903f0d79e8fa3be85625175f4cdd6d0bdebff67fd8c35506` | sha256 of downloaded `.crate` | `b5e6df7`                              | 2026-12-14T01:30:20Z | match  |
| [kindling-service](https://crates.io/crates/kindling-service/0.5.0)     | 0.5.0   | `0fd341169cc259b1df89dfe3d00f8850fbb163cfb1312309135d85c801ecd69e` | `Cargo.lock` checksum         | `b5e6df7`                              | 2026-12-14T01:30:21Z | match  |
| [kindling-server](https://crates.io/crates/kindling-server/0.5.0)       | 0.5.0   | `d8765a15fa1e9324a7955bf53f566c1c3abd7b501760ff820924fd21ffa8c920` | `Cargo.lock` checksum         | `b5e6df7`                              | 2026-12-14T01:30:22Z | match  |
| [kindling-store](https://crates.io/crates/kindling-store/0.5.0)         | 0.5.0   | `7109087250ecba5022a03fd250abb64e93219866d09b96c4a7b48a7a49fbd317` | `Cargo.lock` checksum         | `b5e6df7`                              | 2026-12-14T01:30:22Z | match  |
| [kindling-provider](https://crates.io/crates/kindling-provider/0.5.0)   | 0.5.0   | `37cb339c2fea1b444c7a8e5bec02a391c8725b63411b5459c00c34899aea7b78` | `Cargo.lock` checksum         | `b5e6df7`                              | 2026-12-14T01:30:23Z | match  |
| [kindling-types](https://crates.io/crates/kindling-types/0.5.0)         | 0.5.0   | `d0567a3c3c366003a9a2448d3c6ab91bc46345b4988200ad20ae640eea4db305` | `Cargo.lock` checksum         | `b5e6df7`                              | 2026-12-14T01:30:24Z | match  |

`cargo install --locked` warned that the packaged 0.5.0 `Cargo.lock` pins
versions that are yanked on crates.io (`serde`, `serde_core` and `serde_derive`
1.0.229, `pin-project-lite` 0.2.17). The install still succeeds; the next
release should refresh the lockfile.

## Round-trip

The scratch program connects only to the daemon the harness started (auto-spawn
disabled). For each key it appends a generic event, replays it, and expects a
byte-identical receipt and a `Conflict` on changed content. After each restart
it looks the key up and expects the commit receipt, byte for byte, plus the
original payload.

1. Start the daemon, commit `key-a`, then stop it with **SIGKILL** (crash).
2. Restart, look up `key-a`, commit `key-b`, then stop with **SIGTERM**.
3. Restart, look up `key-a` and `key-b`.

### Transcript

```text
[2026-12-14T01:30:03Z] host=herdr uname=Linux 6.17.13-1-pve x86_64
[2026-12-14T01:30:03Z] binary kindling 0.5.0 sha256=519682ac201a307b795a8b508f166677c2b0bcde9037f6fd715ad626beadf8e4
[2026-12-14T01:30:03Z] kindling-client from crates.io: name = "kindling-client" version = "0.5.0" source = "registry+https://github.com/rust-lang/crates.io-index"
[2026-12-14T01:30:03Z] daemon started pid=326227
[2026-12-14T01:30:03Z] STEP commit key-a
capability generic-event@1: GenericEventLimits { max_payload_bytes: 262144, max_key_bytes: 256, max_schema_name_bytes: 128, project_quota_bytes: None, secret_detector_version: 1 }
receipt {"eventId":"d782c0a2-29f1-4453-a25a-08e3417c4e82","envelopeVersion":1,"schemaName":"kinteg.roundtrip","schemaVersion":1,"key":"key-a","scope":{"projectId":"8369127dbba1"},"digest":"sha256:f962f08dd8f655eecd1a54dca93a38eb00df95f2c18886bda61ec1ca93f098c4","committedAt":1797211803970}
PASS replay: byte-identical receipt
PASS conflict on changed content: Mismatch { existing: GenericEventReceipt { event_id: "d782c0a2-29f1-4453-a25a-08e3417c4e82", envelope_version: 1, schema_name: "kinteg.roundtrip", schema_version: 1, key: "key-a", scope: GenericEventScope { project_id: "8369127dbba1", session_id: None, repo_id: None, agent_id: None, user_id: None, task_id: None }, digest: "sha256:f962f08dd8f655eecd1a54dca93a38eb00df95f2c18886bda61ec1ca93f098c4", committed_at: 1797211803970 } }
[2026-12-14T01:30:04Z] daemon pid=326227 stopped with SIGKILL
[2026-12-14T01:30:04Z] daemon started pid=326247
[2026-12-14T01:30:04Z] STEP lookup key-a after crash restart
capability generic-event@1: GenericEventLimits { max_payload_bytes: 262144, max_key_bytes: 256, max_schema_name_bytes: 128, project_quota_bytes: None, secret_detector_version: 1 }
receipt {"eventId":"d782c0a2-29f1-4453-a25a-08e3417c4e82","envelopeVersion":1,"schemaName":"kinteg.roundtrip","schemaVersion":1,"key":"key-a","scope":{"projectId":"8369127dbba1"},"digest":"sha256:f962f08dd8f655eecd1a54dca93a38eb00df95f2c18886bda61ec1ca93f098c4","committedAt":1797211803970}
PASS lookup after restart: receipt byte-identical, payload intact
[2026-12-14T01:30:04Z] STEP commit key-b
capability generic-event@1: GenericEventLimits { max_payload_bytes: 262144, max_key_bytes: 256, max_schema_name_bytes: 128, project_quota_bytes: None, secret_detector_version: 1 }
receipt {"eventId":"d94486ce-c628-4560-8ffd-3be37c99ceb5","envelopeVersion":1,"schemaName":"kinteg.roundtrip","schemaVersion":1,"key":"key-b","scope":{"projectId":"8369127dbba1"},"digest":"sha256:bcc92598c67d0e075002d5fc28477d33a359236576dc89f43c5d20dfccd10c19","committedAt":1797211804178}
PASS replay: byte-identical receipt
PASS conflict on changed content: Mismatch { existing: GenericEventReceipt { event_id: "d94486ce-c628-4560-8ffd-3be37c99ceb5", envelope_version: 1, schema_name: "kinteg.roundtrip", schema_version: 1, key: "key-b", scope: GenericEventScope { project_id: "8369127dbba1", session_id: None, repo_id: None, agent_id: None, user_id: None, task_id: None }, digest: "sha256:bcc92598c67d0e075002d5fc28477d33a359236576dc89f43c5d20dfccd10c19", committed_at: 1797211804178 } }
[2026-12-14T01:30:04Z] daemon pid=326247 stopped with SIGTERM
[2026-12-14T01:30:04Z] daemon started pid=326272
[2026-12-14T01:30:04Z] STEP lookup key-a after graceful restart
capability generic-event@1: GenericEventLimits { max_payload_bytes: 262144, max_key_bytes: 256, max_schema_name_bytes: 128, project_quota_bytes: None, secret_detector_version: 1 }
receipt {"eventId":"d782c0a2-29f1-4453-a25a-08e3417c4e82","envelopeVersion":1,"schemaName":"kinteg.roundtrip","schemaVersion":1,"key":"key-a","scope":{"projectId":"8369127dbba1"},"digest":"sha256:f962f08dd8f655eecd1a54dca93a38eb00df95f2c18886bda61ec1ca93f098c4","committedAt":1797211803970}
PASS lookup after restart: receipt byte-identical, payload intact
[2026-12-14T01:30:04Z] STEP lookup key-b after graceful restart
capability generic-event@1: GenericEventLimits { max_payload_bytes: 262144, max_key_bytes: 256, max_schema_name_bytes: 128, project_quota_bytes: None, secret_detector_version: 1 }
receipt {"eventId":"d94486ce-c628-4560-8ffd-3be37c99ceb5","envelopeVersion":1,"schemaName":"kinteg.roundtrip","schemaVersion":1,"key":"key-b","scope":{"projectId":"8369127dbba1"},"digest":"sha256:bcc92598c67d0e075002d5fc28477d33a359236576dc89f43c5d20dfccd10c19","committedAt":1797211804178}
PASS lookup after restart: receipt byte-identical, payload intact
[2026-12-14T01:30:04Z] daemon pid=326272 stopped with SIGTERM
[2026-12-14T01:30:04Z] RESULT pass
```

## Reproduce

`Cargo.toml`:

```toml
[package]
name = "kinteg-015e-roundtrip"
version = "0.0.0"
edition = "2021"
publish = false

[dependencies]
kindling-client = "=0.5.0"
tokio = { version = "1", features = ["rt-multi-thread", "macros"] }
serde_json = "1"
```

`src/main.rs`:

```rust
//! KINTEG-015e post-publish check: keyed commit / restart / lookup against crates.io 0.5.0.
//! Usage: roundtrip <socket> <project-root> <step> <key> [receipt-file]
use std::{io, path::PathBuf, sync::Arc};
use kindling_client::*;

const SCHEMA: &str = "kinteg.roundtrip";

fn event(key: &str, payload: &[u8]) -> GenericEvent {
    GenericEvent {
        envelope_version: 1,
        schema_name: SCHEMA.into(),
        schema_version: 1,
        key: key.into(),
        scope_ids: ScopeIds::default(),
        payload: payload.to_vec(),
    }
}

fn payload(key: &str) -> Vec<u8> { format!("post-publish round-trip payload for {key}").into_bytes() }

#[tokio::main]
async fn main() {
    let a: Vec<String> = std::env::args().collect();
    let (socket, root, step, key) = (&a[1], &a[2], a[3].as_str(), &a[4]);
    let receipt_file = a.get(5).map(PathBuf::from);
    let mut cfg = ClientConfig::defaults().expect("config");
    cfg.socket_path = PathBuf::from(socket);
    cfg.project_root = root.clone();
    // Never auto-spawn: the harness controls exactly which daemon answers.
    cfg.spawn = Spawner::Custom(Arc::new(|| Err(io::Error::other("auto-spawn disabled"))));
    let client = Client::with_config(cfg);
    let opts = GenericEventOptions::default();

    match client.generic_event_support().await {
        Ok(Some(limits)) => println!("capability generic-event@1: {limits:?}"),
        other => { eprintln!("FAIL capability: {other:?}"); std::process::exit(1) }
    }

    match step {
        "commit" => {
            let r1 = client.append_generic_event(&event(key, &payload(key)), &opts).await.expect("append");
            let r2 = client.append_generic_event(&event(key, &payload(key)), &opts).await.expect("replay");
            let j1 = serde_json::to_string(&r1).unwrap();
            let j2 = serde_json::to_string(&r2).unwrap();
            println!("receipt {j1}");
            if j1 != j2 { eprintln!("FAIL replay receipt differs: {j2}"); std::process::exit(1) }
            println!("PASS replay: byte-identical receipt");
            match client.append_generic_event(&event(key, b"different content"), &opts).await {
                Err(AppendEventError::Conflict(c)) => println!("PASS conflict on changed content: {c:?}"),
                other => { eprintln!("FAIL expected conflict, got {other:?}"); std::process::exit(1) }
            }
            std::fs::write(receipt_file.unwrap(), j1).unwrap();
        }
        "lookup" => {
            let saved = std::fs::read_to_string(receipt_file.unwrap()).unwrap();
            match client.lookup_generic_event(SCHEMA, key, &opts).await.expect("lookup") {
                GenericEventLookup::Found { receipt, payload: p } => {
                    let j = serde_json::to_string(&receipt).unwrap();
                    println!("receipt {j}");
                    if j != saved { eprintln!("FAIL receipt after restart differs from commit receipt"); std::process::exit(1) }
                    if p != payload(key) { eprintln!("FAIL payload differs"); std::process::exit(1) }
                    println!("PASS lookup after restart: receipt byte-identical, payload intact");
                }
                other => { eprintln!("FAIL expected Found, got {other:?}"); std::process::exit(1) }
            }
        }
        _ => panic!("unknown step"),
    }
}
```

`run.sh` (beside `install/` and `roundtrip/`):

```bash
#!/usr/bin/env bash
# KINTEG-015e post-publish keyed commit / restart / lookup round-trip.
set -euo pipefail
S="$(cd "$(dirname "$0")" && pwd)"
BIN="$S/install/bin/kindling"; RT="$S/roundtrip/target/release/kinteg-015e-roundtrip"
H="$S/home"; P="$S/project"; SOCK="$H/kindling.sock"
rm -rf "$H" "$P"; mkdir -p "$H" "$P"
log(){ printf '[%s] %s\n' "$(date -u +%FT%TZ)" "$*"; }
start(){ "$BIN" serve --socket "$SOCK" --kindling-home "$H" >>"$S/daemon.log" 2>&1 & DPID=$!
  for _ in $(seq 100); do [ -S "$SOCK" ] && "$BIN" --version >/dev/null && break; sleep 0.1; done
  log "daemon started pid=$DPID"; }
stop(){ local sig=$1; kill -"$sig" "$DPID"; wait "$DPID" 2>/dev/null || true
  rm -f "$SOCK"; log "daemon pid=$DPID stopped with SIG$sig"; }
log "host=$(hostname) uname=$(uname -srm)"
log "binary $("$BIN" --version) sha256=$(sha256sum "$BIN" | cut -d' ' -f1)"
log "kindling-client from crates.io: $(grep -A2 'name = "kindling-client"' "$S/roundtrip/Cargo.lock" | tr '\n' ' ')"
start
log "STEP commit key-a"; "$RT" "$SOCK" "$P" commit key-a "$S/receipt-a.json"
stop KILL
start
log "STEP lookup key-a after crash restart"; "$RT" "$SOCK" "$P" lookup key-a "$S/receipt-a.json"
log "STEP commit key-b"; "$RT" "$SOCK" "$P" commit key-b "$S/receipt-b.json"
stop TERM
start
log "STEP lookup key-a after graceful restart"; "$RT" "$SOCK" "$P" lookup key-a "$S/receipt-a.json"
log "STEP lookup key-b after graceful restart"; "$RT" "$SOCK" "$P" lookup key-b "$S/receipt-b.json"
stop TERM
log "RESULT pass"
```
