#!/bin/sh
# Publish the kindling workspace crates to crates.io in dependency order.
#
# crates.io requires a crate's dependencies to already be published before it
# can be published, so the order below is a topological sort of the intra-
# workspace dependency graph (leaves first, umbrella last):
#
#   kindling-types       (no intra-workspace deps)
#   kindling-store       -> types
#   kindling-provider    -> store, types
#   kindling-service     -> types, store, provider   (filter folded in)
#   kindling-server      -> types, store, service
#   kindling-client      -> types   (spool is an opt-in feature). NOTE: a
#                          versioned dev-dependency on kindling-server forces
#                          server to publish FIRST, even though it's not a prod dep.
#   kindling-runtime     -> types, client, server   (the anvil-first integration
#                          facade; bundles embedded daemon + durable spooled emit.
#                          Publishes AFTER client + server since it depends on both.)
#   eddacraft-kindling   -> types, store, service, client, server   (the binary,
#                          installs as `kindling`; cli + hook folded in. Published
#                          under `eddacraft-` because the bare `kindling` crate
#                          name on crates.io is owned by an unrelated project.)
#
# Prerequisites (CREDENTIAL-GATED — the maintainer must do these):
#   * A crates.io account + API token: pipe to stdin, e.g.
#     `printf '%s' "$TOKEN" | cargo login` (or set CARGO_REGISTRY_TOKEN).
#   * A clean, committed tree on the release commit/tag.
#   * `scripts/sync-vendored-schema.sh` already run (CI enforces no drift).
#   * Node.js on PATH and network access to https://index.crates.io/ for the
#     yanked-crate check below.
#
# Usage:
#   scripts/publish.sh            # real publish, pausing between crates
#   DRY_RUN=1 scripts/publish.sh  # one workspace dry-run, no publish or sleep
#
# Notes:
#   * Both modes first run `scripts/check-yanked.mjs` (GH-584), which fails if
#     Cargo.lock pins a crates.io version that has been yanked, or if it can't
#     confirm one isn't. Nothing is published or dry-run until it passes; fix
#     it with `cargo update -p <crate>`. There is no override.
#   * crates.io needs a short moment to index a freshly published crate before
#     the next (dependent) crate can resolve it. We pause between publishes.
#     A real run has no checkpoint or skip behavior: if a dependent publish
#     fails with "no matching package", wait for indexing and resume manually
#     from that crate; rerunning this script starts again at the first crate.
#   * DRY_RUN=1 validates the publishable workspace as one unit with
#     `cargo publish --dry-run --workspace --exclude kindling-bench`. This is
#     the Cargo 1.100.1 supported form: per-crate dry-runs can fail to select
#     an unpublished workspace dependency even when the workspace as a whole
#     packages correctly. kindling-bench is private and is not published.
#     Every cargo failure fails the dry-run; no output is pattern-matched into
#     success.
#
# POSIX sh, shellcheck-clean.

set -eu

CRATES="
kindling-types
kindling-store
kindling-provider
kindling-service
kindling-server
kindling-client
kindling-runtime
eddacraft-kindling
"

ROOT=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)
# Run from the workspace root, so the yanked-crate check and cargo read the
# same Cargo.lock whatever directory the script is started from.
cd "$ROOT"
DRY_RUN="${DRY_RUN:-0}"
# Seconds to wait after a successful publish for crates.io to index it.
INDEX_WAIT="${INDEX_WAIT:-20}"

printf '==> node scripts/check-yanked.mjs\n'
node "$ROOT/scripts/check-yanked.mjs" --lockfile "$ROOT/Cargo.lock"

if [ "$DRY_RUN" = "1" ]; then
  printf '==> cargo publish --dry-run --workspace --exclude kindling-bench\n'
  cargo publish --dry-run --workspace --exclude kindling-bench
else
  for crate in $CRATES; do
    printf '==> cargo publish -p %s\n' "$crate"
    cargo publish -p "$crate"
    printf '    waiting %ss for crates.io to index %s...\n' "$INDEX_WAIT" "$crate"
    sleep "$INDEX_WAIT"
  done
fi

printf 'done.\n'
