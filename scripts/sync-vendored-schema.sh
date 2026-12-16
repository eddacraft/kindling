#!/bin/sh
# Sync the canonical cross-language schema contract (and the frozen
# generic-event@1 fixtures) into the per-crate vendored copies that
# `cargo publish` packages.
#
# The repo-root `schema/` directory is the single canonical source of the
# cross-language SQLite schema contract (TypeScript and Rust both read it).
# `cargo publish` only packages files under a crate's own directory, so each
# Rust crate that embeds the contract with `include_str!` keeps a COMMITTED
# vendored copy inside the crate. This script regenerates those copies from the
# canonical source.
#
# Usage:
#   scripts/sync-vendored-schema.sh
#
# CI (the `vendored-schema` job in .github/workflows/rust.yml) runs this, stages
# the vendored copies, then runs `git diff --cached --exit-code` over them (so a
# newly created file counts as drift too); a canonical schema change that was
# not re-synced fails the build.
#
# POSIX sh, shellcheck-clean. Safe to re-run (idempotent).

set -eu

# Resolve the repository root from this script's location so the script works
# regardless of the caller's working directory. Unset CDPATH so a user's CDPATH
# cannot redirect the `cd` below.
unset CDPATH
script_dir=$(cd -- "$(dirname -- "$0")" && pwd)
repo_root=$(cd -- "${script_dir}/.." && pwd)

canonical_dir="${repo_root}/schema"

# Map of "source file -> destination path" pairs. Each crate vendors only the
# contract files it actually embeds or reads:
#   * kindling-store   embeds schema.sql + version.json
#   * kindling-client  embeds version.json (schema-version constant only)
#   * kindling-service tests read the frozen generic-event@1 digest and
#     detector fixtures, so the tests run from the packaged crate (#400)
copy() {
  src="$1"
  dst="$2"
  if [ ! -f "${src}" ]; then
    echo "error: canonical source missing: ${src}" >&2
    exit 1
  fi
  dst_dir=$(dirname -- "${dst}")
  mkdir -p "${dst_dir}"
  cp -- "${src}" "${dst}"
  echo "synced ${src#"${repo_root}/"} -> ${dst#"${repo_root}/"}"
}

copy "${canonical_dir}/schema.sql" \
  "${repo_root}/crates/kindling-store/schema/schema.sql"
copy "${canonical_dir}/version.json" \
  "${repo_root}/crates/kindling-store/schema/version.json"
copy "${canonical_dir}/version.json" \
  "${repo_root}/crates/kindling-client/schema/version.json"
copy "${canonical_dir}/fixtures/generic-event-digest-v1.json" \
  "${repo_root}/crates/kindling-service/tests/fixtures/generic-event-digest-v1.json"
copy "${canonical_dir}/fixtures/generic-event-detector-v1.json" \
  "${repo_root}/crates/kindling-service/tests/fixtures/generic-event-detector-v1.json"

echo "vendored schema copies are up to date."
