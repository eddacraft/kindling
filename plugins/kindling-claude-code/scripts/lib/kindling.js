/**
 * Shared helpers for the kindling memory slash-command scripts (`commands/memory-*.md`).
 *
 * These commands shell out to the `kindling` binary (the plugin's documented
 * prerequisite) and operate the per-project SQLite database in-process via the
 * binary's `--db <path>` flag — the same database the capture/injection hooks
 * (`kindling hook <type>`) write to. Using `--db` keeps these commands working
 * whether or not the `kindling serve` daemon is running, matching the old
 * in-process model.
 *
 * The project-root and database-path resolution below MUST give byte-for-byte
 * the same result as the hooks, which resolve with the Rust
 * `kindling_client::resolve_project_root`, so that the commands target exactly
 * the DB the hooks populated:
 *   - projectRoot: KINDLING_REPO_ROOT (only if cwd is under it) → git toplevel
 *                  → realpathSync.native(path.resolve(cwd)) → path.resolve(cwd)
 *   - dbPath:      KINDLING_DB_PATH override → ~/.kindling/projects/<sha256(root)[:12]>/kindling.db
 * The shared test vectors are in
 * `crates/kindling-client/tests/fixtures/project-root-vectors.json`.
 */

const { createHash } = require('crypto');
const { execFileSync } = require('child_process');
const { existsSync, mkdirSync, realpathSync } = require('fs');
const { homedir } = require('os');
const { join, resolve, dirname, sep } = require('path');

/**
 * Resolve the project root directory.
 *
 * Checks KINDLING_REPO_ROOT first (and only honours it when the cwd is under
 * that root, to prevent cross-project contamination), then falls back to the
 * git toplevel (so the same hash is used regardless of which subdirectory
 * Claude Code launched from), then the canonical cwd: `..` is resolved
 * lexically first, then symlinks and junctions are followed, so a symlink to a
 * non-git directory routes to its target's database. When the path cannot be
 * resolved (it does not exist), the lexical path is used.
 *
 * Uses `realpathSync.native`, never the JS `realpathSync`: only the native one
 * matches the Rust resolver on Windows (long names, drive-letter case, no
 * `\\?\` prefix).
 */
function projectRoot(cwd) {
  const cwdResolved = resolve(cwd);
  const cached = process.env.KINDLING_REPO_ROOT;
  if (cached) {
    // Only honour the override when the cwd is genuinely inside the root.
    // A raw string prefix test would accept siblings (e.g. cwd
    // `/work/repo-copy` for root `/work/repo`); require an exact match or a
    // real path-boundary so we never target another project's hash/DB. A
    // root that already ends in a separator (`/`, `C:\`) is not given another.
    const rootResolved = resolve(cached);
    const rootPrefix = rootResolved.endsWith(sep) ? rootResolved : rootResolved + sep;
    if (cwdResolved === rootResolved || cwdResolved.startsWith(rootPrefix)) {
      return cached;
    }
  }
  try {
    const top = stripTrailingGitNewline(
      execFileSync('git', ['rev-parse', '--show-toplevel'], {
        cwd,
        encoding: 'utf-8',
        stdio: ['pipe', 'pipe', 'pipe'],
        env: gitDiscoveryEnv(),
      }),
    );
    if (top.length > 0) return top;
  } catch {
    // Not a git working tree (or no git): fall through.
  }
  return canonicalPath(cwdResolved);
}

/**
 * The canonical form of an already-resolved path, or the path itself when it
 * cannot be resolved (missing, or a form realpath rejects).
 */
function canonicalPath(resolved) {
  try {
    return realpathSync.native(resolved);
  } catch {
    return resolved;
  }
}

/**
 * Child env for repository discovery: inherit everything except Git variables
 * that redirect `rev-parse` at a different checkout than `cwd`.
 */
function gitDiscoveryEnv() {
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
function stripTrailingGitNewline(s, win32 = process.platform === 'win32') {
  if (win32 && s.endsWith('\r\n')) return s.slice(0, -2);
  if (s.endsWith('\n')) return s.slice(0, -1);
  return s;
}

/**
 * Derive the project-scoped database path from the working directory.
 *
 * KINDLING_DB_PATH overrides everything; otherwise the path is
 * ~/.kindling/projects/<sha256(projectRoot).hex[:12]>/kindling.db.
 * The containing directory is created if missing.
 *
 * Mirrors `getDbPath` in the former `hooks/lib/init.js`.
 */
function dbPath(cwd) {
  if (process.env.KINDLING_DB_PATH) {
    const dir = dirname(process.env.KINDLING_DB_PATH);
    if (!existsSync(dir)) {
      mkdirSync(dir, { recursive: true });
    }
    return process.env.KINDLING_DB_PATH;
  }

  const root = projectRoot(cwd);
  const projectId = createHash('sha256').update(root).digest('hex').slice(0, 12);
  const dir = join(homedir(), '.kindling', 'projects', projectId);
  if (!existsSync(dir)) {
    mkdirSync(dir, { recursive: true });
  }
  return join(dir, 'kindling.db');
}

/**
 * Resolve the `kindling` binary: KINDLING_BIN env override, else `kindling`
 * on PATH.
 */
function kindlingBin() {
  return process.env.KINDLING_BIN || 'kindling';
}

/**
 * Print a friendly "binary missing/failed" message and exit 0.
 *
 * The `kindling` binary is the plugin's documented prerequisite (see README).
 * Rather than throwing a stack trace at the user, the memory commands fail
 * soft with guidance.
 */
function binaryUnavailable(detail) {
  console.log('kindling could not run the `kindling` binary.');
  console.log('');
  console.log('The `kindling` binary is required for the kindling memory commands.');
  console.log('Install it (see the plugin README) and ensure it is on your PATH,');
  console.log('or set KINDLING_BIN to its absolute path.');
  if (detail) {
    console.log('');
    console.log('Details: ' + detail);
  }
  process.exit(0);
}

/**
 * Run `kindling <args...>` and return parsed JSON from stdout.
 *
 * On a missing binary or non-zero exit, prints a friendly message and exits 0
 * (never surfaces a stack trace). The caller's `args` should include `--json`.
 */
function runJson(args) {
  let stdout;
  try {
    stdout = execFileSync(kindlingBin(), args, {
      encoding: 'utf-8',
      stdio: ['pipe', 'pipe', 'pipe'],
      maxBuffer: 32 * 1024 * 1024,
    });
  } catch (err) {
    // ENOENT → binary not found. Otherwise a non-zero exit: the CLI prints a
    // JSON `{ "error": ... }` to stdout, which we surface as guidance.
    if (err && err.code === 'ENOENT') {
      binaryUnavailable('command not found: ' + kindlingBin());
    }
    const out = (err && err.stdout) || '';
    let message = (err && err.message) || 'unknown error';
    try {
      const parsed = JSON.parse(out);
      if (parsed && parsed.error) message = parsed.error;
    } catch {
      // stdout was not JSON; fall back to the raw error message.
    }
    binaryUnavailable(message);
  }

  try {
    return JSON.parse(stdout);
  } catch (err) {
    binaryUnavailable('could not parse kindling output: ' + err.message);
  }
  return undefined;
}

module.exports = { projectRoot, dbPath, kindlingBin, runJson, binaryUnavailable };
