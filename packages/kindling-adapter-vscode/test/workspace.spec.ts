/**
 * Unit tests for per-document workspace routing.
 *
 * These tests do not require a running daemon or a VS Code host. The
 * real-resolver cases use temp directories, a temp git repository and a
 * symlink.
 */

import { execFileSync } from 'node:child_process';
import { mkdirSync, mkdtempSync, realpathSync, rmSync, symlinkSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';

import { describe, it, expect, afterEach, beforeEach, vi } from 'vitest';

import type { Capsule, Kindling, Observation } from '@eddacraft/kindling';

import {
  DEACTIVATE_CLOSE_SIGNALS,
  WorkspaceCapture,
  resolveWorkspaceRoot,
} from '../src/workspace.js';

function makeCapsule(overrides: Partial<Capsule> = {}): Capsule {
  return {
    id: 'cap-1',
    type: 'session',
    intent: 'Editor session',
    status: 'open',
    scopeIds: { sessionId: 's1' },
    observationIds: [],
    createdAt: Date.now(),
    updatedAt: Date.now(),
    ...overrides,
  };
}

function makeObservation(overrides: Partial<Observation> = {}): Observation {
  return {
    id: 'obs-1',
    kind: 'file_diff',
    content: 'Modified files:\n  /tmp/file.ts',
    scopeIds: { sessionId: 's1' },
    ts: Date.now(),
    redacted: false,
    ...overrides,
  };
}

function createMockKindling(): Kindling {
  const openCapsules = new Map<string, Capsule>();
  let capsuleCounter = 0;
  let observationCounter = 0;

  return {
    getOpenCapsule: vi.fn(async (sessionId: string) => openCapsules.get(sessionId) ?? null),
    retrieve: vi.fn(async (options) => ({
      pins: [],
      currentSummary: null,
      candidates: [],
      provenance: {
        query: options.query,
        scopeIds: options.scopeIds ?? {},
        totalCandidates: 0,
        returnedCandidates: 0,
        truncatedDueToTokenBudget: false,
        providerUsed: 'mock',
      },
    })),
    openCapsule: vi.fn(async (args) => {
      capsuleCounter += 1;
      const capsule = makeCapsule({
        id: `cap-${capsuleCounter}`,
        intent: args.intent,
        scopeIds: args.scopeIds ?? {},
      });
      const sid = args.scopeIds?.sessionId;
      if (sid) {
        openCapsules.set(sid, capsule);
      }
      return capsule;
    }),
    appendObservation: vi.fn(async (input, args) => {
      observationCounter += 1;
      const observation = makeObservation({
        id: `obs-${observationCounter}`,
        kind: input.kind,
        content: input.content,
        scopeIds: input.scopeIds,
        ts: input.ts ?? Date.now(),
      });

      if (args?.capsuleId) {
        for (const capsule of openCapsules.values()) {
          if (capsule.id === args.capsuleId) {
            capsule.observationIds.push(observation.id);
          }
        }
      }

      return observation;
    }),
    closeCapsule: vi.fn(async (id, _args) => {
      for (const [sessionId, capsule] of openCapsules.entries()) {
        if (capsule.id === id) {
          const closed = { ...capsule, status: 'closed' as const };
          openCapsules.delete(sessionId);
          return closed;
        }
      }
      return makeCapsule({ id, status: 'closed' });
    }),
  } as unknown as Kindling;
}

describe('resolveWorkspaceRoot', () => {
  const app = resolve('/workspace/app');
  const lib = resolve('/workspace/lib');
  const nested = join(app, 'packages', 'core');
  const folders = [app, lib, nested];

  it('returns the folder that contains the file', () => {
    expect(resolveWorkspaceRoot(join(lib, 'src', 'index.ts'), folders)).toBe(lib);
  });

  it('picks the longest match when folders are nested', () => {
    expect(resolveWorkspaceRoot(join(nested, 'src', 'util.ts'), folders)).toBe(nested);
    expect(resolveWorkspaceRoot(join(app, 'README.md'), folders)).toBe(app);
  });

  it('does not match a sibling path that only shares a prefix', () => {
    const appV2 = resolve('/workspace/app-v2');
    expect(resolveWorkspaceRoot(join(appV2, 'file.ts'), [app, lib])).toBeUndefined();
  });

  it('returns undefined for a file outside every workspace folder', () => {
    expect(resolveWorkspaceRoot(resolve('/tmp/scratch.ts'), folders)).toBeUndefined();
  });

  it('returns undefined when there are no workspace folders', () => {
    expect(resolveWorkspaceRoot(join(app, 'file.ts'), [])).toBeUndefined();
  });
});

describe('WorkspaceCapture (mocked Kindling)', () => {
  let clients: Map<string, Kindling>;
  let capture: WorkspaceCapture;

  beforeEach(() => {
    clients = new Map();
    capture = new WorkspaceCapture({
      sessionId: 's1',
      createKindling: (projectRoot) => {
        const kindling = createMockKindling();
        clients.set(projectRoot ?? '', kindling);
        return kindling;
      },
    });
  });

  it('sends each save to the Kindling client for the containing workspace', async () => {
    const app = resolve('/workspace/app');
    const lib = resolve('/workspace/lib');
    const folders = [app, lib];

    const savedApp = await capture.captureSave(join(app, 'src', 'a.ts'), folders, 1);
    const savedLib = await capture.captureSave(join(lib, 'src', 'b.ts'), folders, 2);

    expect(savedApp.observation?.scopeIds.repoId).toBe(app);
    expect(savedLib.observation?.scopeIds.repoId).toBe(lib);

    const appClient = clients.get(app);
    const libClient = clients.get(lib);
    expect(appClient).toBeDefined();
    expect(libClient).toBeDefined();
    expect(appClient).not.toBe(libClient);
    expect(appClient!.appendObservation).toHaveBeenCalledOnce();
    expect(libClient!.appendObservation).toHaveBeenCalledOnce();
    expect(appClient!.openCapsule).toHaveBeenCalledOnce();
    expect(libClient!.openCapsule).toHaveBeenCalledOnce();
  });

  it("searches the workspace repo across sessions, without this window's session id", async () => {
    const app = resolve('/workspace/app');
    await capture.ensureSession(app);

    await capture.search('tokenizer', app);

    const client = clients.get(app)!;
    expect(client.retrieve).toHaveBeenCalledOnce();
    const options = vi.mocked(client.retrieve).mock.calls[0]![0];
    expect(options.scopeIds).toEqual({ repoId: app });
    expect(options.scopeIds).not.toHaveProperty('sessionId');
    expect(options.query).toBe('tokenizer');
    expect(options.maxCandidates).toBe(10);
  });

  it('searches unscoped when no workspace folder is open', async () => {
    await capture.search('tokenizer');

    const client = clients.get('')!;
    const options = vi.mocked(client.retrieve).mock.calls[0]![0];
    expect(options.scopeIds).toEqual({});
  });

  it('skips files outside the workspace without touching any client', async () => {
    const app = resolve('/workspace/app');
    const result = await capture.captureSave(resolve('/tmp/outside.ts'), [app]);

    expect(result.skipped).toBe(true);
    expect(result.error).toBe('outside workspace');
    expect(result.observation).toBeUndefined();
    expect(clients.size).toBe(0);
  });

  it('reuses the session already opened for a workspace', async () => {
    const app = resolve('/workspace/app');
    await capture.ensureSession(app);
    await capture.captureSave(join(app, 'a.ts'), [app]);
    await capture.captureSave(join(app, 'b.ts'), [app]);

    expect(clients.get(app)!.openCapsule).toHaveBeenCalledOnce();
    expect(clients.get(app)!.appendObservation).toHaveBeenCalledTimes(2);
  });

  it('closes every editor capsule on deactivate without a summary (#364)', async () => {
    const app = resolve('/workspace/app');
    const lib = resolve('/workspace/lib');
    const folders = [app, lib];
    await capture.captureSave(join(app, 'a.ts'), folders);
    await capture.captureSave(join(lib, 'b.ts'), folders);

    const appCapsuleId = (await vi.mocked(clients.get(app)!.openCapsule).mock.results[0]!.value).id;
    const libCapsuleId = (await vi.mocked(clients.get(lib)!.openCapsule).mock.results[0]!.value).id;

    await capture.closeOnDeactivate();

    for (const [root, capsuleId] of [
      [app, appCapsuleId],
      [lib, libCapsuleId],
    ] as const) {
      const close = vi.mocked(clients.get(root)!.closeCapsule);
      expect(close).toHaveBeenCalledOnce();
      const [id, args] = close.mock.calls[0]!;
      expect(id).toBe(capsuleId);
      expect(args).toEqual({});
      expect(args).not.toHaveProperty('generateSummary');
      expect(args).not.toHaveProperty('summaryContent');
      expect(args).not.toHaveProperty('confidence');
    }
    expect(capture.getActiveSessions()).toEqual([]);
  });
});

describe('DEACTIVATE_CLOSE_SIGNALS', () => {
  it('carries only the close reason, no summary fields (#364)', () => {
    expect(DEACTIVATE_CLOSE_SIGNALS).toEqual({ reason: 'extension_deactivate' });
    expect(DEACTIVATE_CLOSE_SIGNALS).not.toHaveProperty('summaryContent');
    expect(DEACTIVATE_CLOSE_SIGNALS).not.toHaveProperty('summaryConfidence');
  });
});

describe('WorkspaceCapture project-root resolution (#344)', () => {
  const repo = resolve('/work/repo');
  const sub = join(repo, 'packages', 'web');
  const other = join(repo, 'packages', 'api');

  let clients: Map<string, Kindling>;
  let resolveRoot: ReturnType<typeof vi.fn<(folder: string) => string>>;
  let capture: WorkspaceCapture;

  beforeEach(() => {
    clients = new Map();
    resolveRoot = vi.fn((folder: string) =>
      folder.startsWith(repo) ? repo : `${folder}-resolved`,
    );
    capture = new WorkspaceCapture({
      sessionId: 's1',
      resolveRoot,
      createKindling: (projectRoot) => {
        const kindling = createMockKindling();
        clients.set(projectRoot ?? '', kindling);
        return kindling;
      },
    });
  });

  it('sends a save in a subfolder workspace to the client for the resolved root', async () => {
    const saved = await capture.captureSave(join(sub, 'src', 'a.ts'), [sub], 1);

    expect(saved.observation?.scopeIds.repoId).toBe(repo);
    expect([...clients.keys()]).toEqual([repo]);
    const client = clients.get(repo)!;
    expect(client.appendObservation).toHaveBeenCalledOnce();
    const capsuleArgs = vi.mocked(client.openCapsule).mock.calls[0]![0];
    expect(capsuleArgs.scopeIds?.repoId).toBe(repo);
  });

  it('resolves each workspace folder once across several saves', async () => {
    await capture.captureSave(join(sub, 'a.ts'), [sub]);
    await capture.captureSave(join(sub, 'b.ts'), [sub]);
    await capture.captureSave(join(sub, 'c.ts'), [sub]);
    expect(capture.rootFor(sub)).toBe(repo);

    expect(resolveRoot).toHaveBeenCalledTimes(1);
    expect(resolveRoot).toHaveBeenCalledWith(sub);
  });

  it('shares one client and one session between folders that resolve to one root', async () => {
    const folders = [sub, other];
    await capture.captureSave(join(sub, 'a.ts'), folders);
    await capture.captureSave(join(other, 'b.ts'), folders);

    expect(clients.size).toBe(1);
    const client = clients.get(repo)!;
    expect(client.openCapsule).toHaveBeenCalledOnce();
    expect(client.appendObservation).toHaveBeenCalledTimes(2);
    expect(resolveRoot).toHaveBeenCalledTimes(2);
  });

  it('skips a file outside every folder without resolving any folder', async () => {
    const result = await capture.captureSave(resolve('/tmp/outside.ts'), [sub]);

    expect(result).toEqual({ skipped: true, error: 'outside workspace' });
    expect(resolveRoot).not.toHaveBeenCalled();
    expect(clients.size).toBe(0);
  });

  it('searches with the resolved root as repoId', async () => {
    await capture.search('tokenizer', capture.rootFor(sub));

    const client = clients.get(repo)!;
    const options = vi.mocked(client.retrieve).mock.calls[0]![0];
    expect(options.scopeIds).toEqual({ repoId: repo });
  });
});

describe('WorkspaceCapture with the real resolver (#344)', () => {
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

  function gitEnv(): NodeJS.ProcessEnv {
    const env = { ...process.env };
    delete env.GIT_DIR;
    delete env.GIT_WORK_TREE;
    return env;
  }

  function captureWithClients(clients: Map<string, Kindling>): WorkspaceCapture {
    return new WorkspaceCapture({
      sessionId: 's1',
      createKindling: (projectRoot) => {
        const kindling = createMockKindling();
        clients.set(projectRoot ?? '', kindling);
        return kindling;
      },
    });
  }

  it('routes a git subfolder workspace to the git toplevel', async () => {
    const repo = join(scratch('kindling-vscode-git-'), 'repo');
    const sub = join(repo, 'packages', 'web');
    mkdirSync(sub, { recursive: true });
    execFileSync('git', ['init', '-q'], { cwd: repo, env: gitEnv(), stdio: 'pipe' });
    const toplevel = execFileSync('git', ['rev-parse', '--show-toplevel'], {
      cwd: repo,
      encoding: 'utf8',
      env: gitEnv(),
    }).replace(/\r?\n$/, '');

    const clients = new Map<string, Kindling>();
    const capture = captureWithClients(clients);
    const saved = await capture.captureSave(join(sub, 'index.ts'), [sub]);

    expect(saved.observation?.scopeIds.repoId).toBe(toplevel);
    expect([...clients.keys()]).toEqual([toplevel]);
  });

  it.skipIf(process.platform === 'win32')(
    'routes a symlinked non-git workspace to its target realpath',
    async () => {
      const base = realpathSync.native(scratch('kindling-vscode-link-'));
      const real = join(base, 'p');
      const link = join(base, 'plink');
      mkdirSync(real);
      symlinkSync(real, link, 'dir');

      const clients = new Map<string, Kindling>();
      const capture = captureWithClients(clients);
      const saved = await capture.captureSave(join(link, 'index.ts'), [link]);

      expect(saved.observation?.scopeIds.repoId).toBe(real);
      expect([...clients.keys()]).toEqual([real]);
    },
  );
});
