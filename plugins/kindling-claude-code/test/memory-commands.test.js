/**
 * End-to-end tests for the memory slash-command scripts (`commands/memory-*.md`).
 *
 * These scripts shell out to the `kindling` binary, so the tests need a built
 * binary. Point `KINDLING_BIN` at it (e.g. the Rust workspace's
 * `target/debug/kindling`). When the binary is absent the daemon-backed tests
 * fail loudly (rather than silently skip), so `pnpm test` reports the gap;
 * set `KINDLING_TEST_OFFLINE=1` (or run `pnpm test:offline`) to skip them.
 *
 * Each test seeds observations via `kindling log ... --db <tmp>` and then runs
 * the memory scripts against the same temp DB (via `KINDLING_DB_PATH`),
 * asserting the human-readable output and the resulting DB state.
 *
 * Run:
 *   KINDLING_BIN=/abs/path/to/target/debug/kindling node --test test/
 */

const test = require('node:test');
const assert = require('node:assert');
const { createHash } = require('node:crypto');
const { execFileSync } = require('node:child_process');
const {
  mkdtempSync,
  mkdirSync,
  existsSync,
  readFileSync,
  realpathSync,
  symlinkSync,
} = require('node:fs');
const { tmpdir } = require('node:os');
const { join, resolve, posix, win32 } = require('node:path');

const SCRIPTS = join(__dirname, '..', 'scripts');
const { projectRoot, dbPath } = require(join(SCRIPTS, 'lib', 'kindling.js'));

function resolveBin() {
  const bin = process.env.KINDLING_BIN;
  if (!bin) return null;
  if (!existsSync(bin)) return null;
  return bin;
}

const KINDLING_BIN = resolveBin();
const OFFLINE = process.env.KINDLING_TEST_OFFLINE === '1';

// The daemon-backed memory command tests are the point of this suite: a missing
// binary must be reported, not silently skipped. `pnpm test:offline` (or
// KINDLING_TEST_OFFLINE=1) is the explicit opt-out.
if (!KINDLING_BIN && !OFFLINE) {
  test('daemon-backed memory command tests require a built binary', () => {
    assert.fail(
      'KINDLING_BIN not set or binary missing. Run `cargo build` and set ' +
        'KINDLING_BIN, or run `pnpm test:offline` to skip the memory command tests.',
    );
  });
}

const skip = KINDLING_BIN
  ? false
  : 'KINDLING_BIN not set or binary missing — skipping memory command tests';

/** Fresh temp DB + env for one test. */
function freshEnv() {
  const dir = mkdtempSync(join(tmpdir(), 'kindling-mem-'));
  const db = join(dir, 'kindling.db');
  return {
    db,
    env: {
      ...process.env,
      KINDLING_BIN,
      KINDLING_DB_PATH: db,
    },
  };
}

/** `kindling log <content> --db <db>` (seed an observation). */
function seed(db, content) {
  execFileSync(KINDLING_BIN, ['log', content, '--db', db], { stdio: 'pipe' });
}

/** Run a memory command script with the given args and return stdout. */
function runScript(name, args, env) {
  return execFileSync('node', [join(SCRIPTS, name), ...args], {
    env,
    encoding: 'utf-8',
  });
}

/** `kindling <verb...> --json` against the temp DB, parsed. */
function cliJson(db, args) {
  const out = execFileSync(KINDLING_BIN, [...args, '--db', db, '--json'], {
    encoding: 'utf-8',
  });
  return JSON.parse(out);
}

// --- projectRoot path containment (no binary required) ----------------------
//
// KINDLING_REPO_ROOT must only be honoured when the cwd is genuinely inside the
// root. A raw string prefix test would wrongly accept a sibling directory
// (e.g. `/work/repo-copy` for root `/work/repo`), letting a command target
// another project's hash → DB. These tests pin the real path-boundary check.

test('projectRoot honours KINDLING_REPO_ROOT for the exact root', () => {
  const root = mkdtempSync(join(tmpdir(), 'kindling-root-'));
  const saved = process.env.KINDLING_REPO_ROOT;
  process.env.KINDLING_REPO_ROOT = root;
  try {
    assert.equal(projectRoot(root), root);
  } finally {
    if (saved === undefined) delete process.env.KINDLING_REPO_ROOT;
    else process.env.KINDLING_REPO_ROOT = saved;
  }
});

test('projectRoot honours KINDLING_REPO_ROOT for a child path', () => {
  const root = mkdtempSync(join(tmpdir(), 'kindling-root-'));
  const child = join(root, 'nested', 'sub');
  mkdirSync(child, { recursive: true });
  const saved = process.env.KINDLING_REPO_ROOT;
  process.env.KINDLING_REPO_ROOT = root;
  try {
    assert.equal(projectRoot(child), root);
  } finally {
    if (saved === undefined) delete process.env.KINDLING_REPO_ROOT;
    else process.env.KINDLING_REPO_ROOT = saved;
  }
});

test('projectRoot rejects a sibling path sharing a string prefix', () => {
  const root = mkdtempSync(join(tmpdir(), 'kindling-root-'));
  // A sibling whose path starts with `root` as a raw string but is NOT inside
  // it: `<root>-copy`. The override must be ignored here.
  const sibling = root + '-copy';
  mkdirSync(sibling, { recursive: true });
  const saved = process.env.KINDLING_REPO_ROOT;
  process.env.KINDLING_REPO_ROOT = root;
  try {
    const resolved = projectRoot(sibling);
    assert.notEqual(resolved, root, 'sibling path must not resolve to the override root');
    assert.equal(resolved, resolve(sibling));
  } finally {
    if (saved === undefined) delete process.env.KINDLING_REPO_ROOT;
    else process.env.KINDLING_REPO_ROOT = saved;
  }
});

function gitEnv() {
  const env = { ...process.env };
  delete env.GIT_DIR;
  delete env.GIT_WORK_TREE;
  return env;
}

function git(cwd, args) {
  execFileSync(
    'git',
    [
      '-c',
      'user.name=kindling',
      '-c',
      'user.email=k@example.com',
      '-c',
      'commit.gpgsign=false',
      '-c',
      'init.defaultBranch=main',
      ...args,
    ],
    { cwd, env: gitEnv(), stdio: 'pipe' },
  );
}

function initRepo(parent, name) {
  const repo = join(parent, name);
  mkdirSync(repo, { recursive: true });
  git(repo, ['init', '-q']);
  return repo;
}

function isolatedToplevel(cwd) {
  const out = execFileSync('git', ['rev-parse', '--show-toplevel'], {
    cwd,
    encoding: 'utf-8',
    env: gitEnv(),
  });
  if (process.platform === 'win32' && out.endsWith('\r\n')) return out.slice(0, -2);
  return out.endsWith('\n') ? out.slice(0, -1) : out;
}

function withEnv(vars, fn) {
  const saved = {};
  for (const key of Object.keys(vars)) {
    saved[key] = process.env[key];
    if (vars[key] === undefined) delete process.env[key];
    else process.env[key] = vars[key];
  }
  try {
    return fn();
  } finally {
    for (const key of Object.keys(vars)) {
      if (saved[key] === undefined) delete process.env[key];
      else process.env[key] = saved[key];
    }
  }
}

test('projectRoot ignores GIT_WORK_TREE pointing at another checkout', () => {
  const dir = mkdtempSync(join(tmpdir(), 'kindling-git-'));
  const repoA = initRepo(dir, 'a');
  const repoB = initRepo(dir, 'b');
  withEnv({ GIT_WORK_TREE: repoB }, () => {
    assert.equal(projectRoot(repoA), isolatedToplevel(repoA));
  });
});

test('projectRoot linked worktree reports its own root even with Git overrides', () => {
  const dir = mkdtempSync(join(tmpdir(), 'kindling-wt-'));
  const repo = initRepo(dir, 'repo');
  git(repo, ['commit', '-q', '--allow-empty', '-m', 'init']);
  const wt = join(dir, 'wt');
  git(repo, ['worktree', 'add', '-q', '-b', 'side', wt]);
  const nested = join(wt, 'sub');
  mkdirSync(nested);
  const other = initRepo(dir, 'other');
  withEnv({ GIT_DIR: join(other, '.git'), GIT_WORK_TREE: other }, () => {
    const expected = isolatedToplevel(wt);
    assert.equal(projectRoot(wt), expected);
    assert.equal(projectRoot(nested), expected);
    assert.notEqual(expected, isolatedToplevel(repo));
  });
});

test('projectRoot preserves trailing whitespace in a repository path', () => {
  const dir = mkdtempSync(join(tmpdir(), 'kindling-ws-'));
  const repo = join(dir, 'repo ');
  mkdirSync(repo);
  if (repo.trimEnd() === repo) return;
  git(repo, ['init', '-q']);
  const root = projectRoot(repo);
  assert.equal(root, isolatedToplevel(repo));
  assert.notEqual(root, root.trim());
});

test('projectRoot preserves a trailing carriage return in a POSIX repository path', () => {
  if (process.platform === 'win32') return;
  const dir = mkdtempSync(join(tmpdir(), 'kindling-cr-'));
  const plain = initRepo(dir, 'repo');
  const withCr = initRepo(dir, 'repo\r');
  assert.equal(projectRoot(withCr), isolatedToplevel(withCr));
  assert.notEqual(projectRoot(withCr), projectRoot(plain));
});

// --- Canonical fallback and shared vectors (#344) ---------------------------
//
// The hooks (`kindling hook`, the Rust `kindling_client::resolve_project_root`)
// route a non-git directory by its canonical path, so a symlink and its target
// share one database. `dbPath` must hash the same string or the memory
// commands open a different database from the one the hooks wrote.

const VECTORS = JSON.parse(
  readFileSync(
    join(
      __dirname,
      '..',
      '..',
      '..',
      'crates',
      'kindling-client',
      'tests',
      'fixtures',
      'project-root-vectors.json',
    ),
    'utf-8',
  ),
);

const ROUTING_ENV = {
  KINDLING_DB_PATH: undefined,
  KINDLING_REPO_ROOT: undefined,
  GIT_DIR: undefined,
  GIT_WORK_TREE: undefined,
};

function hashedDb(home, root) {
  const id = createHash('sha256').update(root).digest('hex').slice(0, 12);
  return join(home, '.kindling', 'projects', id, 'kindling.db');
}

test(
  'dbPath routes a symlink to a non-git directory to the real path database',
  { skip: process.platform === 'win32' && 'directory symlinks need privilege on Windows' },
  () => {
    const base = realpathSync.native(mkdtempSync(join(tmpdir(), 'kindling-link-')));
    const home = join(base, 'home');
    const real = join(base, 'p');
    const link = join(base, 'plink');
    mkdirSync(home);
    mkdirSync(real);
    symlinkSync(real, link, 'dir');
    withEnv({ ...ROUTING_ENV, HOME: home, USERPROFILE: home }, () => {
      assert.equal(projectRoot(link), real);
      assert.equal(projectRoot(real), real);
      assert.equal(dbPath(link), dbPath(real));
      assert.equal(dbPath(link), hashedDb(home, real));
    });
  },
);

test('dbPath for a git repository still hashes the raw toplevel', () => {
  const base = mkdtempSync(join(tmpdir(), 'kindling-gitdb-'));
  const home = join(base, 'home');
  mkdirSync(home);
  const repo = initRepo(base, 'repo');
  const nested = join(repo, 'src');
  mkdirSync(nested);
  withEnv({ ...ROUTING_ENV, HOME: home, USERPROFILE: home }, () => {
    const top = isolatedToplevel(repo);
    assert.equal(dbPath(nested), hashedDb(home, top));
    assert.equal(dbPath(repo), hashedDb(home, top));
  });
});

test('projectRoot falls back to the lexical path when the directory is missing', () => {
  const base = mkdtempSync(join(tmpdir(), 'kindling-missing-'));
  const missing = join(base, 'does', 'not', 'exist');
  withEnv(ROUTING_ENV, () => {
    assert.equal(projectRoot(missing), resolve(missing));
  });
});

test('projectRoot honours KINDLING_REPO_ROOT set to the filesystem root', () => {
  const fsRoot = resolve('/');
  const cwd = mkdtempSync(join(tmpdir(), 'kindling-fsroot-'));
  withEnv({ ...ROUTING_ENV, KINDLING_REPO_ROOT: fsRoot }, () => {
    assert.equal(projectRoot(cwd), fsRoot);
  });
});

test('path.resolve matches the shared normalize vectors', () => {
  for (const { input, expected } of VECTORS.normalize.posix) {
    assert.equal(posix.resolve(input), expected, `posix ${input}`);
  }
  for (const { input, expected } of VECTORS.normalize.win32) {
    assert.equal(win32.resolve(input), expected, `win32 ${input}`);
  }
});

test('realpathSync.native never returns a verbatim prefix the vectors strip', () => {
  // The Rust resolver strips `\\?\X:` and `\\?\UNC\` from its canonical path to
  // match what realpathSync.native returns; every stripped form is plain.
  for (const row of VECTORS.stripVerbatim) {
    if (row.expected !== null) assert.ok(!row.expected.startsWith('\\\\?\\'), row.input);
  }
  assert.ok(!realpathSync.native(tmpdir()).startsWith('\\\\?\\'));
});

test('memory-search finds seeded content', { skip }, () => {
  const { db, env } = freshEnv();
  seed(db, 'implemented oauth token refresh in the auth module');
  seed(db, 'fixed caching bug in the retrieval layer');

  const out = runScript('memory-search.js', ['oauth', 'token'], env);
  assert.match(out, /Search Results/);
  assert.match(out, /oauth token refresh/);

  // Search must print the observation id so /kindling:memory-forget can consume it.
  const obs = cliJson(db, ['list', 'observations']);
  const target = obs.find((o) => o.content.includes('oauth token refresh'));
  assert.ok(target, 'seeded oauth observation should exist');
  assert.match(out, new RegExp('\\[' + target.id + '\\]'));
  assert.match(out, /Use \/kindling:memory-forget/);
});

test('memory-search from a subdirectory finds captures with any repoId', { skip }, () => {
  // Inside a git repository, from a subdirectory: one row stored with the
  // project root as repoId (today's hooks) and one with the raw subdirectory
  // (hooks before #343). Search covers the whole project database, so both match.
  const { db, env } = freshEnv();
  const repo = initRepo(mkdtempSync(join(tmpdir(), 'kindling-sub-')), 'repo');
  const sub = join(repo, 'crates', 'sub');
  mkdirSync(sub, { recursive: true });
  const root = isolatedToplevel(sub);
  execFileSync(KINDLING_BIN, ['log', 'lantern at the root', '--repo', root, '--db', db]);
  execFileSync(KINDLING_BIN, ['log', 'lantern in a subdir', '--repo', sub, '--db', db]);

  const scriptEnv = { ...env };
  delete scriptEnv.GIT_DIR;
  delete scriptEnv.GIT_WORK_TREE;
  const out = execFileSync('node', [join(SCRIPTS, 'memory-search.js'), 'lantern'], {
    cwd: sub,
    env: scriptEnv,
    encoding: 'utf-8',
  });
  assert.match(out, /lantern at the root/);
  assert.match(out, /lantern in a subdir/);
});

test('memory-search ids can be passed to memory-forget', { skip }, () => {
  const { db, env } = freshEnv();
  seed(db, 'sensitive observation mentioning secretword');
  seed(db, 'unrelated observation');

  const searchOut = runScript('memory-search.js', ['secretword'], env);
  assert.match(searchOut, /secretword/);

  const idMatch = searchOut.match(
    /\[([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})\]/i,
  );
  assert.ok(idMatch, 'search output should include an observation id');
  const id = idMatch[1];

  const listed = cliJson(db, ['list', 'observations']);
  const target = listed.find((o) => o.content.includes('secretword'));
  assert.equal(id, target.id, 'printed id should be the matching observation');

  const forgetOut = runScript('memory-forget.js', [id], env);
  assert.match(forgetOut, /Redacted observation:/);

  const after = runScript('memory-search.js', ['secretword'], env);
  assert.doesNotMatch(after, /Search Results/);
  assert.doesNotMatch(after, /sensitive observation mentioning secretword/);
});

test('memory-status reports counts and db path', { skip }, () => {
  const { db, env } = freshEnv();
  seed(db, 'first observation');
  seed(db, 'second observation');

  const out = runScript('memory-status.js', [], env);
  assert.match(out, /Observations: 2/);
  assert.match(out, /Pins:\s+0/);
  assert.ok(out.includes(db), 'status should print the db path');
});

test('memory-pin pins the most recent observation; pins lists it', { skip }, () => {
  const { db, env } = freshEnv();
  seed(db, 'older observation');
  seed(db, 'newest observation about widgets');

  const pinOut = runScript('memory-pin.js', ['note about widgets'], env);
  assert.match(pinOut, /Pinned observation:/);
  assert.match(pinOut, /newest observation about widgets/);

  // The most-recent observation is the one that got pinned.
  const recent = cliJson(db, ['list', 'observations', '--limit', '1']);
  const pins = cliJson(db, ['list', 'pins']);
  assert.equal(pins.length, 1);
  assert.equal(pins[0].targetId, recent[0].id);
  assert.equal(pins[0].reason, 'note about widgets');

  const pinsOut = runScript('memory-pins.js', [], env);
  assert.match(pinsOut, /Pinned Observations/);
  assert.match(pinsOut, /note about widgets/);
});

test('memory-pin parses a --ttl token into an expiry', { skip }, () => {
  const { db, env } = freshEnv();
  seed(db, 'ttl target observation');

  const before = Date.now();
  const out = runScript('memory-pin.js', ['keep me', '--ttl', '7d'], env);
  assert.match(out, /Expires:/);

  const pins = cliJson(db, ['list', 'pins']);
  assert.equal(pins.length, 1);
  // 7d = 604800000 ms; allow a generous window for execution time.
  const expected = before + 7 * 86400000;
  assert.ok(
    Math.abs(pins[0].expiresAt - expected) < 60000,
    `expiresAt ${pins[0].expiresAt} should be ~7d from now (${expected})`,
  );
  // The note must have the --ttl token stripped out.
  assert.equal(pins[0].reason, 'keep me');
});

test('memory-pin reports nothing to pin on an empty db', { skip }, () => {
  const { env } = freshEnv();
  const out = runScript('memory-pin.js', ['note'], env);
  assert.match(out, /No observations to pin yet\./);
});

test('memory-unpin removes a pin by id prefix', { skip }, () => {
  const { db, env } = freshEnv();
  seed(db, 'observation to pin then unpin');
  runScript('memory-pin.js', ['temp pin'], env);

  const pins = cliJson(db, ['list', 'pins']);
  assert.equal(pins.length, 1);
  const prefix = pins[0].id.slice(0, 8);

  const out = runScript('memory-unpin.js', [prefix], env);
  assert.match(out, /Removed pin:/);
  assert.match(out, /Remaining pins: 0/);

  const after = cliJson(db, ['list', 'pins']);
  assert.equal(after.length, 0);
});

test('memory-unpin reports not-found for an unknown prefix', { skip }, () => {
  const { db, env } = freshEnv();
  seed(db, 'an observation');
  const out = runScript('memory-unpin.js', ['nopenope'], env);
  assert.match(out, /Pin not found: nopenope/);
});

test('memory-unpin aborts on an ambiguous prefix without unpinning', { skip }, () => {
  const { db, env } = freshEnv();
  // Every pin id starts with the literal `pin_`, so that prefix matches all of
  // them — a deterministic ambiguous prefix once more than one pin exists.
  seed(db, 'first pin target');
  runScript('memory-pin.js', ['pin one'], env);
  seed(db, 'second pin target');
  runScript('memory-pin.js', ['pin two'], env);

  const before = cliJson(db, ['list', 'pins']);
  assert.equal(before.length, 2);

  const out = runScript('memory-unpin.js', ['pin_'], env);
  assert.match(out, /Ambiguous pin id/);
  assert.doesNotMatch(out, /Removed pin:/);

  // Both pins must survive.
  const after = cliJson(db, ['list', 'pins']);
  assert.equal(after.length, 2);
});

test('memory-forget redacts by prefix; search no longer finds it', { skip }, () => {
  const { db, env } = freshEnv();
  seed(db, 'sensitive observation mentioning secretword');
  seed(db, 'unrelated observation');

  // Confirm search finds it first.
  const before = runScript('memory-search.js', ['secretword'], env);
  assert.match(before, /secretword/);

  const obs = cliJson(db, ['list', 'observations']);
  const target = obs.find((o) => o.content.includes('secretword'));
  const prefix = target.id.slice(0, 8);

  const out = runScript('memory-forget.js', [prefix], env);
  assert.match(out, /Redacted observation:/);
  assert.match(out, /secretword/);

  // After redaction, search must not surface it.
  const after = runScript('memory-search.js', ['secretword'], env);
  assert.doesNotMatch(after, /Search Results/);
});

test('memory-forget reports not-found for an unknown prefix', { skip }, () => {
  const { db, env } = freshEnv();
  seed(db, 'an observation');
  const out = runScript('memory-forget.js', ['nopenope'], env);
  assert.match(out, /Observation not found: nopenope/);
});

test('memory-forget aborts on an ambiguous prefix without redacting', { skip }, () => {
  const { db, env } = freshEnv();
  // Observation ids are UUIDs (16 possible first hex chars). Seeding 17 of them
  // guarantees, by pigeonhole, that at least two share a first character — a
  // deterministic ambiguous one-char prefix.
  for (let i = 0; i < 17; i++) seed(db, 'ambiguity observation number ' + i);
  const obs = cliJson(db, ['list', 'observations']);

  const counts = new Map();
  for (const o of obs) {
    const c = String(o.id)[0];
    counts.set(c, (counts.get(c) || 0) + 1);
  }
  let prefix = null;
  for (const [c, n] of counts) {
    if (n >= 2) {
      prefix = c;
      break;
    }
  }
  assert.ok(prefix, 'expected at least two observation ids to share a first char');

  const out = runScript('memory-forget.js', [prefix], env);
  assert.match(out, /Ambiguous observation id/);
  assert.doesNotMatch(out, /Redacted observation:/);

  // Nothing must have been redacted.
  const after = cliJson(db, ['list', 'observations']);
  assert.ok(
    after.every((o) => !o.redacted),
    'no observation should be redacted after an aborted ambiguous forget',
  );
});

test('memory-forget redacts an exact id older than the first list page', { skip }, () => {
  const { db, env } = freshEnv();
  // Shrink the list window so three rows span two pages without seeding 500+.
  env.KINDLING_FORGET_PAGE_SIZE = '2';
  seed(db, 'oldest observation unique-forget-needle');
  seed(db, 'middle observation');
  seed(db, 'newest observation');

  const obs = cliJson(db, ['list', 'observations', '--limit', '10']);
  assert.equal(obs.length, 3);
  const oldest = obs[obs.length - 1];
  assert.ok(oldest.content.includes('unique-forget-needle'));

  const out = runScript('memory-forget.js', [oldest.id], env);
  assert.match(out, /Redacted observation:/);
  assert.match(out, /unique-forget-needle/);

  const after = cliJson(db, ['list', 'observations', '--limit', '10']);
  const row = after.find((o) => o.id === oldest.id);
  assert.equal(row.redacted, 1);
});

test('memory-forget treats a prefix as ambiguous when matches span list pages', { skip }, () => {
  const { db, env } = freshEnv();
  const pageSize = 2;
  env.KINDLING_FORGET_PAGE_SIZE = String(pageSize);

  // UUIDs: 16 first hex chars. 17 rows guarantee a shared prefix; extra newer
  // rows then push the older match past the first page.
  for (let i = 0; i < 17; i++) seed(db, 'cross-page observation ' + i);

  function listed() {
    return cliJson(db, ['list', 'observations', '--limit', '100']);
  }

  function matchIndices(rows, prefix) {
    return rows.map((o, i) => (String(o.id).startsWith(prefix) ? i : -1)).filter((i) => i >= 0);
  }

  let obs = listed();
  const counts = new Map();
  for (const o of obs) {
    const c = String(o.id)[0];
    counts.set(c, (counts.get(c) || 0) + 1);
  }
  let prefix = null;
  for (const [c, n] of counts) {
    if (n >= 2) {
      prefix = c;
      break;
    }
  }
  assert.ok(prefix, 'expected at least two observation ids to share a first char');

  while (true) {
    obs = listed();
    const idxs = matchIndices(obs, prefix);
    assert.ok(idxs.length >= 2, 'prefix should keep matching at least two ids');
    if (Math.max(...idxs) >= pageSize) break;
    seed(db, 'newer observation to push a match onto the next page');
  }

  const out = runScript('memory-forget.js', [prefix], env);
  assert.match(out, /Ambiguous observation id/);
  assert.doesNotMatch(out, /Redacted observation:/);

  const after = listed();
  assert.ok(
    after.every((o) => !o.redacted),
    'no observation should be redacted after an aborted cross-page ambiguous forget',
  );
});

test('scripts fail soft (exit 0) when the binary is missing', { skip }, () => {
  const { env } = freshEnv();
  const badEnv = { ...env, KINDLING_BIN: '/nonexistent/kindling-binary' };
  // execFileSync throws on non-zero exit; a clean run means exit 0.
  const out = execFileSync('node', [join(SCRIPTS, 'memory-status.js')], {
    env: badEnv,
    encoding: 'utf-8',
  });
  assert.match(out, /could not run the `kindling` binary/);
});
