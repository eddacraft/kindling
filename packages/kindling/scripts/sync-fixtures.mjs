#!/usr/bin/env node
// Derive the PUBLIC, versioned adapter hook-payload fixtures from their
// in-repository sources.
//
// The engine's source of truth for Claude Code capture mapping is
// `crates/kindling/tests/fixtures/capture-cases.json` (generated from the REAL
// Node adapter and asserted byte-for-byte against the Rust hook by
// `crates/kindling/tests/capture_mapping.rs`). OpenCode and PocketFlow each keep
// their canonical case list beside their adapter tests, where the real adapter
// code validates it. Adapter authors should NOT copy doc examples; they should
// test against these published, pinnable artifacts so they cannot drift from
// actual adapter behaviour unnoticed.
//
// For each family this script wraps the source cases in a versioned envelope
// and writes two identical copies:
//
//   1. `fixtures/hook-payloads/<adapter>.json` — the canonical, repo-root,
//      publicly discoverable artifact (parallels the top-level `schema/`).
//   2. `packages/kindling/fixtures/hook-payloads/<adapter>.json` — the vendored
//      copy the package ships, exposed via the `@eddacraft/kindling` fixture
//      exports.
//
// Usage:
//   node packages/kindling/scripts/sync-fixtures.mjs          # write
//   node packages/kindling/scripts/sync-fixtures.mjs --check  # verify, no write
//
// The `--check` mode (and the adapter/consumer fixture tests) fail on any drift,
// the same guarantee `sync-types.mjs` gives the generated bindings. Deterministic
// and offline: no network, no clock, stable key order.

import { mkdir, readFile, writeFile } from 'node:fs/promises';
import { existsSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const here = dirname(fileURLToPath(import.meta.url));
const packageRoot = join(here, '..');
const repoRoot = join(packageRoot, '..', '..');

// Bump when an ENVELOPE shape changes in a breaking way. Consumers pin on this.
const FIXTURE_VERSION = '1.0';
const generatorRel = 'packages/kindling/scripts/sync-fixtures.mjs';

const families = [
  {
    adapter: 'claude-code',
    sourceRel: 'crates/kindling/tests/fixtures/capture-cases.json',
    description:
      'Public hook-payload fixtures for kindling adapter authors. Each case is a ' +
      'captured hook input (snake_case stdin shape) and the exact observation the ' +
      'engine produces. Derived from the internal capture-mapping source; do not edit by hand.',
  },
  {
    adapter: 'opencode',
    sourceRel: 'packages/kindling-adapter-opencode/test/fixtures/hook-payload-cases.json',
    description:
      'Public hook-payload fixtures for kindling adapter authors. Each case is an ' +
      "OpenCode event and the exact observation input the adapter's mapEvent produces. " +
      'Derived from the adapter source fixtures; do not edit by hand.',
  },
  {
    adapter: 'pocketflow',
    sourceRel: 'packages/kindling-adapter-pocketflow/test/fixtures/hook-payload-cases.json',
    description:
      'Public hook-payload fixtures for kindling adapter authors. Each case drives ' +
      'the real PocketFlow KindlingNode/KindlingFlow lifecycle and carries the exact ' +
      'observation inputs it emits. Derived from the adapter source fixtures; do not edit by hand.',
  },
];

function outputRel(adapter) {
  return `fixtures/hook-payloads/${adapter}.json`;
}

function vendoredOutputRel(adapter) {
  return `packages/kindling/fixtures/hook-payloads/${adapter}.json`;
}

/** Build the deterministic published payload string for one family. */
async function buildPayload(family) {
  const sourcePath = join(repoRoot, family.sourceRel);
  if (!existsSync(sourcePath)) {
    console.error(`error: fixture source missing: ${family.sourceRel}`);
    process.exit(1);
  }

  const cases = JSON.parse(await readFile(sourcePath, 'utf8'));
  if (!Array.isArray(cases)) {
    console.error(`error: fixture source must be a JSON array: ${family.sourceRel}`);
    process.exit(1);
  }

  const payload = {
    version: FIXTURE_VERSION,
    description: family.description,
    adapter: family.adapter,
    source: family.sourceRel,
    generator: generatorRel,
    cases,
  };
  return JSON.stringify(payload, null, 2) + '\n';
}

/** Every output this run is responsible for, with its expected content. */
async function expectedOutputs() {
  const expected = [];
  for (const family of families) {
    const payload = await buildPayload(family);
    for (const rel of [outputRel(family.adapter), vendoredOutputRel(family.adapter)]) {
      expected.push({ family, rel, path: join(repoRoot, rel), payload });
    }
  }
  return expected;
}

async function main() {
  const check = process.argv.includes('--check');
  const expected = await expectedOutputs();

  if (check) {
    // Compare STRUCTURALLY (whitespace-independent): the committed copies are
    // reformatted by the repo formatter (oxfmt), so only the data is asserted.
    // Re-stringify both through a compact serializer — key order is preserved by
    // JSON.parse, so this stays a strict, order-sensitive content check.
    let drift = false;
    for (const { rel, path, payload } of expected) {
      if (!existsSync(path)) {
        console.error(`drift: missing ${rel} (run \`node ${generatorRel}\`)`);
        drift = true;
        continue;
      }
      const expectedCompact = JSON.stringify(JSON.parse(payload));
      const actualCompact = JSON.stringify(JSON.parse(await readFile(path, 'utf8')));
      if (actualCompact !== expectedCompact) {
        console.error(`drift: ${rel} is out of date with its source`);
        drift = true;
      }
    }
    if (drift) process.exit(1);
    console.log(
      `fixture families up to date: ${families.map((family) => family.adapter).join(', ')}`,
    );
    return;
  }

  for (const { rel, path, payload } of expected) {
    await mkdir(dirname(path), { recursive: true });
    await writeFile(path, payload, 'utf8');
    console.log(`wrote ${rel}`);
  }
}

main().catch((err) => {
  console.error(err);
  process.exit(1);
});
