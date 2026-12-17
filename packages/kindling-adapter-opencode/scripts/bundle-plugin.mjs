#!/usr/bin/env node
/**
 * Bundle the kindling OpenCode plugin into a single self-contained ESM file
 * for embedding in the `kindling` binary (`kindling init --opencode`).
 *
 * Mirrors `packages/kindling-adapter-vscode/scripts/package-vsix.mjs`: esbuild
 * inlines the adapter and the thin client, leaving only `node:*` builtins
 * external (OpenCode's Bun runtime provides them). Because the plugin is one
 * file with no `schema/` tree next to it, the canonical `schema/version.json`
 * is injected at build time through the `__KINDLING_SCHEMA_VERSION_JSON__`
 * define the thin client reads (see `packages/kindling/src/config.ts`).
 *
 * Output: `crates/kindling/assets/opencode-plugin.js`, which is committed so
 * `cargo build` / `cargo test` / `cargo install` need no Node or esbuild. A CI
 * drift gate rebuilds it and fails if it no longer matches the TS source.
 */

import { readFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

import { build } from 'esbuild';

const pkgDir = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const repoRoot = resolve(pkgDir, '..', '..');

const ENTRY = join(pkgDir, 'src', 'opencode', 'plugin.ts');
const OUT = join(repoRoot, 'crates', 'kindling', 'assets', 'opencode-plugin.js');

// The thin client bundles for Node; the plugin runs on Bun, which implements
// the `node:*` builtins the client uses.
const NODE_TARGET = 'node18';

function readSchemaVersionJson() {
  const candidates = [
    join(repoRoot, 'schema', 'version.json'),
    join(pkgDir, 'node_modules', '@eddacraft', 'kindling', 'schema', 'version.json'),
  ];
  const found = candidates.find((candidate) => {
    try {
      readFileSync(candidate, 'utf8');
      return true;
    } catch {
      return false;
    }
  });
  if (!found) {
    throw new Error(`could not find schema/version.json (looked in: ${candidates.join(', ')})`);
  }
  return readFileSync(found, 'utf8');
}

async function runBundle(outfile) {
  await build({
    entryPoints: [ENTRY],
    outfile,
    bundle: true,
    platform: 'node',
    format: 'esm',
    target: NODE_TARGET,
    external: [],
    sourcemap: false,
    minify: false,
    logLevel: 'warning',
    // Pin the working directory so esbuild's `// path` module comments are
    // stable regardless of where the script is invoked from (the committed
    // bundle is drift-checked against a fresh rebuild in CI).
    absWorkingDir: repoRoot,
    define: {
      __KINDLING_SCHEMA_VERSION_JSON__: JSON.stringify(readSchemaVersionJson()),
    },
  });
}

export function parseOutFile(argv) {
  const index = argv.indexOf('--out');
  if (index === -1) return OUT;
  const value = argv[index + 1];
  if (!value) throw new Error('--out requires a path argument');
  return resolve(value);
}

export async function bundlePlugin({ argv = process.argv.slice(2), outfile } = {}) {
  const out = outfile ?? parseOutFile(argv);
  await runBundle(out);
  return { outfile: out };
}

function invokedDirectly() {
  const entry = process.argv[1];
  if (!entry) return false;
  return import.meta.url === pathToFileURL(resolve(entry)).href;
}

if (invokedDirectly()) {
  bundlePlugin()
    .then(({ outfile }) => {
      console.log(`OpenCode plugin bundle written to ${outfile}`);
    })
    .catch((error) => {
      console.error(error instanceof Error ? error.message : error);
      process.exit(1);
    });
}
