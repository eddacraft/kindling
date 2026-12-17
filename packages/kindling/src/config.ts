/**
 * Client configuration, default socket/project-root resolution, and the
 * compiled schema version.
 *
 * Mirrors `kindling_client::config` (Rust): same default socket path
 * (`~/.kindling/kindling.sock`, `KINDLING_SOCK` override), the same project-root
 * resolution the Claude Code hook uses, and the same schema version sourced from
 * the canonical `schema/version.json`.
 */

import { execFileSync } from 'node:child_process';
import { existsSync, readFileSync, realpathSync } from 'node:fs';
import { homedir } from 'node:os';
import { dirname, join, resolve, sep } from 'node:path';
import { fileURLToPath } from 'node:url';

/** Socket file name under the kindling home. */
const SOCKET_FILE = 'kindling.sock';

/**
 * Lower bound of the daemon wire version (`wireVersion` in `schema/version.json`)
 * this client accepts from `/v1/health` (`Capability.schemaVersion`).
 *
 * Resolved at module load by walking up from this file to the repo/package
 * root. A vendored copy is bundled into `dist/` at build time (see
 * `scripts/sync-types.mjs` companion `copy:schema` step) so it resolves in the
 * published package too.
 */
export const EXPECTED_SCHEMA_VERSION: number = loadExpectedSchemaVersion();

/** Upper bound of the daemon wire version this client accepts. */
export const MAX_WIRE_VERSION: number = EXPECTED_SCHEMA_VERSION;

/** Latest additive schema revision (`version` in `schema/version.json`) known to this build. */
export const KNOWN_SCHEMA_REVISION: number = loadKnownSchemaRevision();

/**
 * Parse `wireVersion` from a `schema/version.json` string.
 *
 * Reads `wireVersion` rather than `version` so additive schema revisions
 * (where `version` rises above `wireVersion`) do not break wire compatibility.
 */
export function parseWireVersion(raw: string): number {
  const parsed = JSON.parse(raw) as { wireVersion?: unknown };
  if (typeof parsed.wireVersion === 'number') {
    return parsed.wireVersion;
  }
  throw new Error('schema/version.json does not contain a numeric wireVersion field');
}

/**
 * True when `actual` (daemon `Capability.schemaVersion`) falls within the
 * client's accepted wire range `[minExpected, Math.max(minExpected, MAX_WIRE_VERSION)]`.
 */
export function isSupportedWireVersion(
  actual: number,
  minExpected: number = EXPECTED_SCHEMA_VERSION,
): boolean {
  const maxSupported = Math.max(minExpected, MAX_WIRE_VERSION);
  return actual >= minExpected && actual <= maxSupported;
}

/**
 * Schema version JSON injected at bundle time for embedded deployments.
 *
 * The OpenCode plugin is a single self-contained JS file with no `schema/` tree
 * next to it, so its esbuild step `define`s this identifier to the canonical
 * `schema/version.json` text. In the plain package build the identifier is
 * undefined (`typeof` is safe on an undeclared name) and the file lookup below
 * is used.
 */
declare const __KINDLING_SCHEMA_VERSION_JSON__: string | undefined;

function readSchemaVersionJson(): string {
  if (typeof __KINDLING_SCHEMA_VERSION_JSON__ === 'string') {
    return __KINDLING_SCHEMA_VERSION_JSON__;
  }
  const here = dirname(fileURLToPath(import.meta.url));
  // Candidate locations, in order:
  //   1. bundled next to the build output: dist/schema/version.json
  //   2. package-local during dev: packages/kindling/schema/version.json
  //   3. repo-root canonical: <repo>/schema/version.json
  const candidates = [
    join(here, 'schema', 'version.json'),
    join(here, '..', 'schema', 'version.json'),
    join(here, '..', '..', '..', 'schema', 'version.json'),
  ];
  for (const candidate of candidates) {
    try {
      return readFileSync(candidate, 'utf8');
    } catch {
      // try next candidate
    }
  }
  throw new Error('could not locate schema/version.json to determine the expected schema version');
}

function loadExpectedSchemaVersion(): number {
  return parseWireVersion(readSchemaVersionJson());
}

function loadKnownSchemaRevision(): number {
  const parsed = JSON.parse(readSchemaVersionJson()) as { version?: unknown };
  if (typeof parsed.version === 'number') {
    return parsed.version;
  }
  throw new Error('schema/version.json does not contain a numeric version field');
}

/**
 * Default daemon socket path: `$KINDLING_SOCK` if set, else
 * `~/.kindling/kindling.sock`. Replicates the Rust client / hook resolution.
 */
export function defaultSocketPath(): string {
  const override = process.env.KINDLING_SOCK;
  if (override && override.length > 0) {
    return override;
  }
  const home =
    (process.env.HOME && process.env.HOME.length > 0 && process.env.HOME) ||
    (process.env.USERPROFILE && process.env.USERPROFILE.length > 0 && process.env.USERPROFILE) ||
    homedir();
  return join(home, '.kindling', SOCKET_FILE);
}

/**
 * Resolve the project root used for the `X-Kindling-Project` header.
 *
 * This is the rule every integration shares (#344). It mirrors
 * `kindling_client::resolve_project_root` (Rust) and the Claude Code plugin's
 * `projectRoot(cwd)` by rule, not by code; all three are checked against
 * `crates/kindling-client/tests/fixtures/project-root-vectors.json`.
 *
 *   1. `KINDLING_REPO_ROOT` if set AND the resolved cwd is that root or a
 *      path beneath it (component-wise, after normalising the override).
 *      The raw override string is returned.
 *   2. `git rev-parse --show-toplevel` run in `cwd`, with `GIT_DIR` /
 *      `GIT_WORK_TREE` cleared so a parent checkout cannot leak in, and with
 *      only the trailing newline stripped so path characters are preserved.
 *   3. The canonical cwd: `path.resolve(cwd)` (so `..` is handled lexically
 *      first), then `realpathSync.native` to follow symlinks and junctions.
 *      A symlink to a non-git directory therefore shares its target's
 *      database. When the path cannot be resolved (missing, or a form
 *      realpath rejects) the lexical path is used.
 *
 * Step 3 uses `realpathSync.native`, never the JS `realpathSync`: only the
 * native one matches the Rust resolver on Windows (long names, drive-letter
 * case, no `\\?\` prefix).
 */
export function resolveProjectRoot(cwd: string = process.cwd()): string {
  const resolved = resolve(cwd);

  const envRoot = process.env.KINDLING_REPO_ROOT;
  if (envRoot && envRoot.length > 0 && cwdIsUnderRoot(resolved, resolve(envRoot))) {
    return envRoot;
  }

  try {
    const top = stripTrailingGitNewline(
      execFileSync('git', ['rev-parse', '--show-toplevel'], {
        cwd,
        encoding: 'utf8',
        stdio: ['ignore', 'pipe', 'ignore'],
        env: gitDiscoveryEnv(),
      }),
    );
    if (top.length > 0) {
      return top;
    }
  } catch {
    // git unavailable or not a repo — fall through
  }

  return canonicalPath(resolved);
}

/**
 * The canonical form of an already-resolved path, or the path itself when it
 * cannot be resolved (missing, or a form realpath rejects).
 */
function canonicalPath(resolved: string): string {
  try {
    return realpathSync.native(resolved);
  } catch {
    return resolved;
  }
}

/**
 * True when `cwdResolved` is `rootResolved` or a directory under it.
 *
 * Both arguments must already be `path.resolve`d. A raw string prefix would
 * accept siblings (cwd `/work/repo-copy` for root `/work/repo`); require an
 * exact match or a real path-boundary, matching the plugin helper.
 */
function cwdIsUnderRoot(cwdResolved: string, rootResolved: string): boolean {
  if (cwdResolved === rootResolved) {
    return true;
  }
  const prefix = rootResolved.endsWith(sep) ? rootResolved : rootResolved + sep;
  return cwdResolved.startsWith(prefix);
}

/**
 * Child env for repository discovery: inherit everything except Git variables
 * that redirect `rev-parse` at a different checkout than `cwd`.
 */
function gitDiscoveryEnv(): NodeJS.ProcessEnv {
  const env = { ...process.env };
  delete env.GIT_DIR;
  delete env.GIT_WORK_TREE;
  return env;
}

/**
 * Strip the single trailing line terminator Git appends to `--show-toplevel`.
 * On POSIX, `\r` is a valid filename character and Git terminates lines with
 * `\n`, so only `\n` is stripped there.
 */
function stripTrailingGitNewline(s: string, win32: boolean = process.platform === 'win32'): string {
  if (win32 && s.endsWith('\r\n')) return s.slice(0, -2);
  if (s.endsWith('\n')) return s.slice(0, -1);
  return s;
}

/** Options for constructing a {@link Kindling} client. */
export interface KindlingOptions {
  /** Daemon socket path. Default: `$KINDLING_SOCK` or `~/.kindling/kindling.sock`. */
  socketPath?: string;
  /**
   * Project root string sent as `X-Kindling-Project` on every data endpoint.
   * Default: the hook-parity resolution of `process.cwd()`.
   */
  projectRoot?: string;
  /**
   * Path to the `kindling` binary used for auto-spawn. Default resolution:
   * `$KINDLING_BIN` → a binary bundled under this package's `bin/` →
   * `kindling` on `PATH`.
   */
  binaryPath?: string;
  /** Schema version to require from `/v1/health`. Default {@link EXPECTED_SCHEMA_VERSION}. */
  expectedSchemaVersion?: number;
  /** Total auto-spawn connect budget in ms (connect + spawn + poll). Default 1000. */
  connectTimeoutMs?: number;
  /** Interval between socket-connect attempts while polling, in ms. Default 10. */
  pollIntervalMs?: number;
  /** Whether to auto-spawn the daemon on first connect failure. Default true. */
  autoSpawn?: boolean;
}

/** Fully-resolved client configuration. */
export interface ResolvedConfig {
  socketPath: string;
  projectRoot: string;
  binaryPath: string | null;
  expectedSchemaVersion: number;
  connectTimeoutMs: number;
  pollIntervalMs: number;
  autoSpawn: boolean;
}

/** The binary file name (`.exe` on Windows). */
function platformBinaryName(): string {
  return process.platform === 'win32' ? 'kindling.exe' : 'kindling';
}

/** Resolve a binary bundled under this package's `bin/` directory. */
function packagedBinaryPath(): string {
  const here = dirname(fileURLToPath(import.meta.url));
  // dist/config.js -> ../bin/kindling ; src/config.ts -> ../bin/kindling
  return join(here, '..', 'bin', platformBinaryName());
}

/**
 * Resolve the binary path for auto-spawn, in order:
 *   1. explicit `binaryPath` option
 *   2. `$KINDLING_BIN`
 *   3. a binary bundled under this package's `bin/`
 *   4. `null` → `kindling` resolved from `PATH` at spawn time
 *
 * The bundled candidate is existence-checked so resolution genuinely falls
 * through to `PATH`; only step 4 returns `null`.
 */
function resolveBinaryPath(explicit?: string): string | null {
  if (explicit && explicit.length > 0) return explicit;
  const env = process.env.KINDLING_BIN;
  if (env && env.length > 0) return env;

  const bundled = packagedBinaryPath();
  if (existsSync(bundled)) return bundled;

  return null;
}

/** Apply defaults to {@link KindlingOptions}. */
export function resolveConfig(options: KindlingOptions = {}): ResolvedConfig {
  return {
    socketPath: options.socketPath ?? defaultSocketPath(),
    projectRoot: options.projectRoot ?? resolveProjectRoot(),
    binaryPath: resolveBinaryPath(options.binaryPath),
    expectedSchemaVersion: options.expectedSchemaVersion ?? EXPECTED_SCHEMA_VERSION,
    connectTimeoutMs: options.connectTimeoutMs ?? 1000,
    pollIntervalMs: options.pollIntervalMs ?? 10,
    autoSpawn: options.autoSpawn ?? true,
  };
}
