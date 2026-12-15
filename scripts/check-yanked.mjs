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
 * Each index request has a timeout. A network error, a timeout, a 5xx or a
 * 429 is retried a bounded number of times with a short backoff (GH-588); a
 * Retry-After header lengthens the wait, up to a cap, and the whole run shares
 * one retry budget so persistent rate limiting fails fast instead of stalling
 * the release. Any other status (404, for example) is not retried. A request that still fails leaves the version
 * unconfirmed, which is an error.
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
/** Wait before each retry; one retry per entry, so attempts = length + 1. */
export const RETRY_BACKOFF_MS = [1_000, 2_000];
/** Longest wait a Retry-After header can ask for, so a release can't stall. */
export const MAX_RETRY_DELAY_MS = 10_000;
/** Retries allowed across the whole run; once spent, a failure is final. */
export const MAX_TOTAL_RETRIES = 32;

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

/**
 * How long to wait before retry number `retry` (0-based): the backoff, or the
 * server's Retry-After (seconds or an HTTP date) when that is longer, never
 * more than MAX_RETRY_DELAY_MS.
 */
export function retryDelayMs(retry, retryAfter, now = Date.now()) {
  const backoff = RETRY_BACKOFF_MS[Math.min(retry, RETRY_BACKOFF_MS.length - 1)];
  let requested = 0;
  const value = retryAfter?.trim();
  if (value && /^\d+$/.test(value)) requested = Number(value) * 1000;
  else if (value) {
    const at = Date.parse(value);
    if (!Number.isNaN(at)) requested = at - now;
  }
  return Math.min(Math.max(backoff, requested), MAX_RETRY_DELAY_MS);
}

const isRetryableStatus = (status) => status === 429 || status >= 500;

async function fetchIndexEntry(rel, deps) {
  let lastError;
  for (let attempt = 0; attempt <= RETRY_BACKOFF_MS.length; attempt += 1) {
    let retryAfter = null;
    try {
      const res = await deps.fetch(new URL(rel, INDEX_URL), {
        headers: { 'User-Agent': 'kindling-release-check-yanked' },
        signal: AbortSignal.timeout(deps.timeoutMs),
      });
      if (res.ok) return await res.text();
      await res.body?.cancel().catch(() => {});
      lastError = new Error(`index returned HTTP ${res.status}`);
      if (!isRetryableStatus(res.status)) break;
      retryAfter = res.headers.get('retry-after');
    } catch (err) {
      lastError = err;
    }
    if (attempt === RETRY_BACKOFF_MS.length) break;
    if (deps.retriesLeft <= 0) {
      lastError = new Error(`${lastError.message} (no retries left for this run)`);
      break;
    }
    deps.retriesLeft -= 1;
    await deps.sleep(retryDelayMs(attempt, retryAfter));
  }
  throw lastError;
}

async function readIndexEntry(name, indexDir, deps) {
  const rel = indexPath(name);
  if (indexDir) return fs.readFile(path.join(indexDir, rel), 'utf8');
  return fetchIndexEntry(rel, deps);
}

/** 'yanked', 'ok', or an Error explaining why the version can't be confirmed. */
async function checkPackage({ name, version }, indexDir, deps) {
  try {
    const text = await readIndexEntry(name, indexDir, deps);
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

const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

/**
 * Runs the check and returns the exit status. `deps` replaces the network,
 * the clock and the output streams in tests.
 */
export async function main(argv, deps = {}) {
  const {
    fetch: fetchImpl = globalThis.fetch,
    sleep: sleepImpl = sleep,
    timeoutMs = FETCH_TIMEOUT_MS,
    retryBudget = MAX_TOTAL_RETRIES,
    stdout = process.stdout,
    stderr = process.stderr,
  } = deps;
  const net = { fetch: fetchImpl, sleep: sleepImpl, timeoutMs, retriesLeft: retryBudget };
  let lockfile = 'Cargo.lock';
  let indexDir = null;
  for (let i = 0; i < argv.length; i += 1) {
    if (argv[i] === '--lockfile' && argv[i + 1]) lockfile = argv[++i];
    else if (argv[i] === '--index-dir' && argv[i + 1]) indexDir = argv[++i];
    else {
      stderr.write(`check-yanked: unknown argument: ${argv[i]}\n`);
      return 2;
    }
  }

  let text;
  try {
    text = await fs.readFile(lockfile, 'utf8');
  } catch (err) {
    stderr.write(`check-yanked: cannot read ${lockfile}: ${err.message}\n`);
    return 2;
  }

  const { packages, unknownSources } = lockPackages(text);
  if (unknownSources.length > 0) {
    for (const p of unknownSources) {
      stderr.write(`check-yanked: ${p.name} ${p.version}: unrecognised registry ${p.source}\n`);
    }
    stderr.write('check-yanked: cannot check packages from an unrecognised registry.\n');
    return 2;
  }
  if (packages.length === 0) {
    stderr.write(`check-yanked: no crates.io packages found in ${lockfile}\n`);
    return 2;
  }
  const results = Array.from({ length: packages.length });
  let next = 0;
  const worker = async () => {
    while (next < packages.length) {
      const i = next++;
      results[i] = await checkPackage(packages[i], indexDir, net);
    }
  };
  await Promise.all(Array.from({ length: CONCURRENCY }, worker));

  const order = packages
    .map((pkg, i) => ({ ...pkg, result: results[i] }))
    .sort((a, b) => a.name.localeCompare(b.name) || a.version.localeCompare(b.version));
  const yanked = order.filter((p) => p.result === 'yanked');
  const unknown = order.filter((p) => p.result instanceof Error);

  for (const p of yanked) stderr.write(`yanked: ${p.name} ${p.version}\n`);
  for (const p of unknown) {
    stderr.write(`check-yanked: ${p.name} ${p.version}: ${p.result.message}\n`);
  }
  if (yanked.length > 0) {
    stderr.write(
      `check-yanked: ${lockfile} pins ${yanked.length} yanked crates.io version(s); ` +
        'run `cargo update -p <crate>` before publishing.\n',
    );
    return 1;
  }
  if (unknown.length > 0) {
    stderr.write(`check-yanked: could not confirm ${unknown.length} version(s).\n`);
    return 2;
  }
  stdout.write(
    `check-yanked: no yanked crates.io versions in ${lockfile} (${packages.length} checked)\n`,
  );
  return 0;
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  process.exitCode = await main(process.argv.slice(2));
}
