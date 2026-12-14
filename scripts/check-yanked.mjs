#!/usr/bin/env node
/**
 * Fail when Cargo.lock pins a crates.io version that is yanked (GH-584).
 *
 * `cargo build` does not warn about a yanked version that is already locked,
 * so a release can ship a lockfile that `cargo install --locked` then warns
 * about. scripts/publish.sh runs this before anything is published.
 *
 * It reads every crates.io package in the lockfile from the crates.io sparse
 * index (https://index.crates.io/). It has no dependencies, and it fails
 * closed: a version it cannot confirm is not yanked is an error.
 *
 * Usage:
 *   node scripts/check-yanked.mjs [--lockfile Cargo.lock] [--index-dir DIR]
 *
 * --index-dir reads index files from a local directory with the same layout
 * instead of the network (tests and offline mirrors).
 *
 * Exit status: 0 none yanked, 1 at least one yanked, 2 could not check.
 */

import fs from 'node:fs/promises';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const INDEX_URL = 'https://index.crates.io/';
const CRATES_IO_SOURCES = new Set([
  'registry+https://github.com/rust-lang/crates.io-index',
  'sparse+https://index.crates.io/',
]);
const CONCURRENCY = 8;
const FETCH_TIMEOUT_MS = 15_000;
const FETCH_ATTEMPTS = 2;

/** Path of a crate's file in the crates.io index, relative to its root. */
export function indexPath(name) {
  const n = name.toLowerCase();
  if (n.length <= 2) return `${n.length}/${n}`;
  if (n.length === 3) return `3/${n[0]}/${n}`;
  return `${n.slice(0, 2)}/${n.slice(2, 4)}/${n}`;
}

/**
 * The crates.io packages pinned in a Cargo.lock, as {name, version}.
 * Registry sources it does not recognise are returned in `unknownSources`, so
 * the caller can fail closed instead of skipping them.
 */
export function lockPackages(text) {
  const packages = [];
  const unknownSources = [];
  for (const block of text.split(/^\[\[package\]\]\r?$/m).slice(1)) {
    const field = (key) => block.match(new RegExp(`^${key} = "([^"]*)"\\r?$`, 'm'))?.[1];
    const [name, version, source] = [field('name'), field('version'), field('source')];
    if (!name || !version || !source) continue;
    if (CRATES_IO_SOURCES.has(source)) packages.push({ name, version });
    else if (/^(registry|sparse)\+/.test(source)) unknownSources.push({ name, version, source });
  }
  return { packages, unknownSources };
}

/** The crates.io packages pinned in a Cargo.lock, as {name, version}. */
export function registryPackages(text) {
  return lockPackages(text).packages;
}

async function readIndexEntry(name, indexDir) {
  const rel = indexPath(name);
  if (indexDir) return fs.readFile(path.join(indexDir, rel), 'utf8');
  let lastError;
  for (let attempt = 1; attempt <= FETCH_ATTEMPTS; attempt += 1) {
    try {
      const res = await fetch(new URL(rel, INDEX_URL), {
        headers: { 'User-Agent': 'kindling-release-check-yanked' },
        signal: AbortSignal.timeout(FETCH_TIMEOUT_MS),
      });
      if (res.ok) return res.text();
      lastError = new Error(`index returned HTTP ${res.status}`);
      if (res.status < 500) break;
    } catch (err) {
      lastError = err;
    }
  }
  throw lastError;
}

/** 'yanked', 'ok', or an Error explaining why the version can't be confirmed. */
async function checkPackage({ name, version }, indexDir) {
  try {
    const text = await readIndexEntry(name, indexDir);
    for (const line of text.split('\n')) {
      if (!line.trim()) continue;
      const entry = JSON.parse(line);
      if (entry.vers === version) return entry.yanked === true ? 'yanked' : 'ok';
    }
    return new Error('not listed in the index');
  } catch (err) {
    return err instanceof Error ? err : new Error(String(err));
  }
}

async function main(argv) {
  let lockfile = 'Cargo.lock';
  let indexDir = null;
  for (let i = 0; i < argv.length; i += 1) {
    if (argv[i] === '--lockfile' && argv[i + 1]) lockfile = argv[++i];
    else if (argv[i] === '--index-dir' && argv[i + 1]) indexDir = argv[++i];
    else {
      process.stderr.write(`check-yanked: unknown argument: ${argv[i]}\n`);
      return 2;
    }
  }

  let text;
  try {
    text = await fs.readFile(lockfile, 'utf8');
  } catch (err) {
    process.stderr.write(`check-yanked: cannot read ${lockfile}: ${err.message}\n`);
    return 2;
  }

  const { packages, unknownSources } = lockPackages(text);
  if (unknownSources.length > 0) {
    for (const p of unknownSources) {
      process.stderr.write(
        `check-yanked: ${p.name} ${p.version}: unrecognised registry ${p.source}\n`,
      );
    }
    process.stderr.write('check-yanked: cannot check packages from an unrecognised registry.\n');
    return 2;
  }
  if (packages.length === 0) {
    process.stderr.write(`check-yanked: no crates.io packages found in ${lockfile}\n`);
    return 2;
  }
  const results = Array.from({ length: packages.length });
  let next = 0;
  const worker = async () => {
    while (next < packages.length) {
      const i = next++;
      results[i] = await checkPackage(packages[i], indexDir);
    }
  };
  await Promise.all(Array.from({ length: CONCURRENCY }, worker));

  const order = packages
    .map((pkg, i) => ({ ...pkg, result: results[i] }))
    .sort((a, b) => a.name.localeCompare(b.name) || a.version.localeCompare(b.version));
  const yanked = order.filter((p) => p.result === 'yanked');
  const unknown = order.filter((p) => p.result instanceof Error);

  for (const p of yanked) process.stderr.write(`yanked: ${p.name} ${p.version}\n`);
  for (const p of unknown) {
    process.stderr.write(`check-yanked: ${p.name} ${p.version}: ${p.result.message}\n`);
  }
  if (yanked.length > 0) {
    process.stderr.write(
      `check-yanked: ${lockfile} pins ${yanked.length} yanked crates.io version(s); ` +
        'run `cargo update -p <crate>` before publishing.\n',
    );
    return 1;
  }
  if (unknown.length > 0) {
    process.stderr.write(`check-yanked: could not confirm ${unknown.length} version(s).\n`);
    return 2;
  }
  process.stdout.write(
    `check-yanked: no yanked crates.io versions in ${lockfile} (${packages.length} checked)\n`,
  );
  return 0;
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  process.exitCode = await main(process.argv.slice(2));
}
