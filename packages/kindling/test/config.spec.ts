/**
 * Unit tests for config resolution in `config.ts`.
 *
 * No daemon is needed. They cover `resolveConfig().binaryPath` precedence,
 * including the fall-through to `null` (which lets the transport spawn
 * `kindling` from `PATH`), and `resolveProjectRoot` against temp directories,
 * temp git repositories, symlinks and the shared #344 test vectors.
 */

import { execFileSync } from 'node:child_process';
import { mkdtempSync, mkdirSync, readFileSync, realpathSync, rmSync, symlinkSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, posix, resolve, win32 } from 'node:path';

import { afterEach, beforeEach, describe, expect, it } from 'vitest';

import {
  EXPECTED_SCHEMA_VERSION,
  KNOWN_SCHEMA_REVISION,
  MAX_WIRE_VERSION,
  isSupportedWireVersion,
  parseWireVersion,
  resolveConfig,
  resolveProjectRoot,
} from '../src/config.js';

describe('wireVersion range and parse trap', () => {
  it('pins EXPECTED_SCHEMA_VERSION=6, MAX_WIRE_VERSION=6, KNOWN_SCHEMA_REVISION=10', () => {
    expect(EXPECTED_SCHEMA_VERSION).toBe(6);
    expect(MAX_WIRE_VERSION).toBe(6);
    expect(KNOWN_SCHEMA_REVISION).toBe(10);
  });

  it('reads wireVersion when the first version field is 7', () => {
    const raw = JSON.stringify({
      version: 7,
      minReader: 6,
      wireVersion: 6,
      minCompatible: 1,
      ftsTokenizer: 'porter unicode61',
    });
    expect(parseWireVersion(raw)).toBe(6);
  });

  it('accepts wire version 6 and rejects 5 and 7', () => {
    expect(isSupportedWireVersion(5)).toBe(false);
    expect(isSupportedWireVersion(6)).toBe(true);
    expect(isSupportedWireVersion(7)).toBe(false);
  });
});

describe('resolveConfig().binaryPath', () => {
  const original = process.env.KINDLING_BIN;
  afterEach(() => {
    if (original === undefined) delete process.env.KINDLING_BIN;
    else process.env.KINDLING_BIN = original;
  });

  it('prefers an explicit binaryPath option over everything', () => {
    process.env.KINDLING_BIN = '/env/kindling';
    expect(resolveConfig({ binaryPath: '/explicit/kindling' }).binaryPath).toBe(
      '/explicit/kindling',
    );
  });

  it('uses $KINDLING_BIN when no explicit option is given', () => {
    process.env.KINDLING_BIN = '/env/kindling';
    expect(resolveConfig().binaryPath).toBe('/env/kindling');
  });

  it('falls through to null when no binary can be resolved', () => {
    // In the test workspace no bundled `bin/kindling` exists, so resolution must reach the PATH fallback
    // sentinel (`null`) rather than returning a non-existent bundled path.
    delete process.env.KINDLING_BIN;
    expect(resolveConfig().binaryPath).toBeNull();
  });
});

describe('resolveProjectRoot KINDLING_REPO_ROOT', () => {
  const original = process.env.KINDLING_REPO_ROOT;
  afterEach(() => {
    if (original === undefined) delete process.env.KINDLING_REPO_ROOT;
    else process.env.KINDLING_REPO_ROOT = original;
  });

  it('honours the override for the exact root and a child path', () => {
    process.env.KINDLING_REPO_ROOT = '/work/repo';
    expect(resolveProjectRoot('/work/repo')).toBe('/work/repo');
    expect(resolveProjectRoot('/work/repo/src')).toBe('/work/repo');
  });

  it('rejects a sibling directory that shares a string prefix', () => {
    process.env.KINDLING_REPO_ROOT = '/work/repo';
    expect(resolveProjectRoot('/work/repo-copy')).not.toBe('/work/repo');
  });

  it('honours a relative override when cwd is under the resolved root', () => {
    process.env.KINDLING_REPO_ROOT = 'repo';
    expect(resolveProjectRoot('repo/src')).toBe('repo');
    process.env.KINDLING_REPO_ROOT = './repo';
    expect(resolveProjectRoot('repo/src')).toBe('./repo');
  });

  it('rejects a relative sibling that shares a string prefix', () => {
    process.env.KINDLING_REPO_ROOT = 'repo';
    expect(resolveProjectRoot('repo-copy')).not.toBe('repo');
  });
});

describe('resolveProjectRoot', () => {
  const temps: string[] = [];
  const saved: Record<string, string | undefined> = {};

  function remember(key: string): void {
    if (!(key in saved)) saved[key] = process.env[key];
  }

  function restoreEnv(): void {
    for (const [key, value] of Object.entries(saved)) {
      if (value === undefined) delete process.env[key];
      else process.env[key] = value;
    }
    for (const key of Object.keys(saved)) delete saved[key];
  }

  afterEach(() => {
    restoreEnv();
    for (const dir of temps.splice(0)) {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  function gitEnv(): NodeJS.ProcessEnv {
    const env = { ...process.env };
    delete env.GIT_DIR;
    delete env.GIT_WORK_TREE;
    return env;
  }

  function git(cwd: string, args: string[]): void {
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

  function isolatedToplevel(cwd: string): string {
    const out = execFileSync('git', ['rev-parse', '--show-toplevel'], {
      cwd,
      encoding: 'utf8',
      env: gitEnv(),
    });
    if (process.platform === 'win32' && out.endsWith('\r\n')) return out.slice(0, -2);
    return out.endsWith('\n') ? out.slice(0, -1) : out;
  }

  function scratch(prefix: string): string {
    const dir = mkdtempSync(join(tmpdir(), prefix));
    temps.push(dir);
    return dir;
  }

  function initRepo(name = 'repo'): string {
    const repo = join(scratch('kindling-root-'), name);
    mkdirSync(repo, { recursive: true });
    git(repo, ['init', '-q']);
    return repo;
  }

  it('returns the git toplevel at the repo root and from a nested directory', () => {
    const repo = initRepo();
    const nested = join(repo, 'a', 'b');
    mkdirSync(nested, { recursive: true });
    const expected = isolatedToplevel(repo);
    expect(resolveProjectRoot(repo)).toBe(expected);
    expect(resolveProjectRoot(nested)).toBe(expected);
  });

  it('honours KINDLING_REPO_ROOT when cwd is under it', () => {
    const repo = initRepo();
    const nested = join(repo, 'src');
    mkdirSync(nested, { recursive: true });
    remember('KINDLING_REPO_ROOT');
    process.env.KINDLING_REPO_ROOT = repo;
    expect(resolveProjectRoot(nested)).toBe(repo);
  });

  it('ignores KINDLING_REPO_ROOT when cwd is outside it', () => {
    const repo = initRepo();
    const other = scratch('kindling-other-');
    remember('KINDLING_REPO_ROOT');
    process.env.KINDLING_REPO_ROOT = repo;
    expect(resolveProjectRoot(other)).toBe(realpathSync.native(other));
  });

  it('ignores GIT_WORK_TREE pointing at another checkout', () => {
    const repoA = initRepo('a');
    const repoB = initRepo('b');
    remember('GIT_WORK_TREE');
    process.env.GIT_WORK_TREE = repoB;
    expect(resolveProjectRoot(repoA)).toBe(isolatedToplevel(repoA));
  });

  it('ignores GIT_DIR pointing at another checkout from a nested directory', () => {
    const repoA = initRepo('a');
    const repoB = initRepo('b');
    const nested = join(repoA, 'sub');
    mkdirSync(nested, { recursive: true });
    remember('GIT_DIR');
    process.env.GIT_DIR = join(repoB, '.git');
    expect(resolveProjectRoot(nested)).toBe(isolatedToplevel(repoA));
  });

  it('linked worktree reports its own root even with Git overrides', () => {
    const dir = scratch('kindling-wt-');
    const repo = join(dir, 'repo');
    const wt = join(dir, 'wt');
    mkdirSync(repo);
    git(repo, ['init', '-q']);
    git(repo, ['commit', '-q', '--allow-empty', '-m', 'init']);
    git(repo, ['worktree', 'add', '-q', '-b', 'side', wt]);
    const nested = join(wt, 'sub');
    mkdirSync(nested);
    const other = initRepo('other');

    remember('GIT_DIR');
    remember('GIT_WORK_TREE');
    process.env.GIT_DIR = join(other, '.git');
    process.env.GIT_WORK_TREE = other;

    const expected = isolatedToplevel(wt);
    expect(resolveProjectRoot(wt)).toBe(expected);
    expect(resolveProjectRoot(nested)).toBe(expected);
    expect(expected).not.toBe(isolatedToplevel(repo));
  });

  it('preserves trailing whitespace in a repository path', () => {
    const dir = scratch('kindling-ws-');
    const repo = join(dir, 'repo ');
    mkdirSync(repo);
    if (repo.trimEnd() === repo) return;
    git(repo, ['init', '-q']);
    const root = resolveProjectRoot(repo);
    expect(root).toBe(isolatedToplevel(repo));
    expect(root).not.toBe(root.trim());
  });

  it('preserves a trailing carriage return in a POSIX repository path', () => {
    if (process.platform === 'win32') return;
    const dir = scratch('kindling-cr-');
    const plain = join(dir, 'repo');
    const withCr = join(dir, 'repo\r');
    mkdirSync(plain);
    mkdirSync(withCr);
    git(plain, ['init', '-q']);
    git(withCr, ['init', '-q']);
    expect(resolveProjectRoot(withCr)).toBe(isolatedToplevel(withCr));
    expect(resolveProjectRoot(withCr)).not.toBe(resolveProjectRoot(plain));
  });
});

// --- Canonical fallback and shared vectors (#344) ---------------------------
//
// The Rust resolver (`kindling_client::resolve_project_root`) and the Claude
// Code plugin route a non-git directory by its canonical path, so a symlink
// and its target share one database. The thin client must return the same
// string, or the VS Code extension writes into a different project database.

interface ProjectRootVectors {
  normalize: {
    posix: { input: string; expected: string }[];
    win32: { input: string; expected: string }[];
  };
  stripVerbatim: { input: string; prefix: string | null; expected: string | null }[];
}

const VECTORS = JSON.parse(
  readFileSync(
    join(
      import.meta.dirname,
      '..',
      '..',
      '..',
      'crates',
      'kindling-client',
      'tests',
      'fixtures',
      'project-root-vectors.json',
    ),
    'utf8',
  ),
) as ProjectRootVectors;

describe('resolveProjectRoot canonical fallback (#344)', () => {
  const temps: string[] = [];
  const saved = {
    KINDLING_REPO_ROOT: process.env.KINDLING_REPO_ROOT,
    GIT_DIR: process.env.GIT_DIR,
    GIT_WORK_TREE: process.env.GIT_WORK_TREE,
  };

  beforeEach(() => {
    delete process.env.KINDLING_REPO_ROOT;
    delete process.env.GIT_DIR;
    delete process.env.GIT_WORK_TREE;
  });

  afterEach(() => {
    for (const [key, value] of Object.entries(saved)) {
      if (value === undefined) delete process.env[key];
      else process.env[key] = value;
    }
    for (const dir of temps.splice(0)) {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  function scratch(prefix: string): string {
    const dir = mkdtempSync(join(tmpdir(), prefix));
    temps.push(dir);
    return dir;
  }

  it('returns the realpath of a non-git directory', () => {
    const dir = scratch('kindling-real-');
    expect(resolveProjectRoot(dir)).toBe(realpathSync.native(dir));
  });

  it.skipIf(process.platform === 'win32')(
    'routes a symlink to a non-git directory to its target realpath',
    () => {
      const base = realpathSync.native(scratch('kindling-link-'));
      const real = join(base, 'p');
      const link = join(base, 'plink');
      mkdirSync(real);
      symlinkSync(real, link, 'dir');
      expect(resolveProjectRoot(link)).toBe(real);
      expect(resolveProjectRoot(link)).toBe(resolveProjectRoot(real));
    },
  );

  it.skipIf(process.platform === 'win32')(
    'normalises `..` lexically before following symlinks',
    () => {
      // `link/../c` is `base/c` lexically (as path.resolve and the Rust
      // resolver read it), not `<target parent>/c`.
      const base = realpathSync.native(scratch('kindling-dotdot-'));
      const elsewhere = join(base, 'elsewhere', 'deep');
      mkdirSync(elsewhere, { recursive: true });
      mkdirSync(join(base, 'c'));
      symlinkSync(elsewhere, join(base, 'link'), 'dir');
      expect(resolveProjectRoot(`${base}/link/../c`)).toBe(join(base, 'c'));
    },
  );

  it('returns the lexical path for a missing non-git directory', () => {
    const base = scratch('kindling-missing-');
    const missing = join(base, 'does', 'not', 'exist');
    expect(resolveProjectRoot(missing)).toBe(resolve(missing));
    expect(resolveProjectRoot(join(base, 'a', 'b', '..', 'c'))).toBe(resolve(base, 'a', 'c'));
  });

  it('honours KINDLING_REPO_ROOT set to the filesystem root', () => {
    const fsRoot = resolve('/');
    const cwd = scratch('kindling-fsroot-');
    process.env.KINDLING_REPO_ROOT = fsRoot;
    expect(resolveProjectRoot(cwd)).toBe(fsRoot);
  });

  it.skipIf(process.platform === 'win32')(
    'resolves the shared posix normalize vectors to their expected roots',
    () => {
      for (const { input, expected } of VECTORS.normalize.posix) {
        expect(posix.resolve(input), `path.resolve ${input}`).toBe(expected);
        // These inputs are absent (or `/`, which is its own realpath) and not
        // inside a git working tree, so the resolver lands on step 3.
        expect(resolveProjectRoot(input), `resolveProjectRoot ${input}`).toBe(expected);
      }
    },
  );

  it('matches the shared win32 normalize vectors', () => {
    for (const { input, expected } of VECTORS.normalize.win32) {
      expect(win32.resolve(input), `win32 ${input}`).toBe(expected);
    }
  });

  it('never returns a verbatim prefix the vectors strip', () => {
    for (const row of VECTORS.stripVerbatim) {
      if (row.expected !== null) expect(row.expected.startsWith('\\\\?\\'), row.input).toBe(false);
    }
    expect(resolveProjectRoot(scratch('kindling-verbatim-')).startsWith('\\\\?\\')).toBe(false);
  });
});
