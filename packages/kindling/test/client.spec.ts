/**
 * Integration tests for the thin {@link Kindling} client against a REAL daemon.
 *
 * The daemon is the debug `kindling` binary built from the workspace
 * (`cargo build -p kindling --bin kindling` → `target/debug/kindling`). Each
 * test gets a fresh temp `KINDLING_HOME` and a unique socket path, and relies on
 * the client's own auto-spawn (pointed at the built binary via `binaryPath`) to
 * start the daemon. No native Node modules are involved.
 */

import { mkdtempSync, existsSync, readFileSync, rmSync } from 'node:fs';
import { createServer } from 'node:http';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

import { afterEach, describe, expect, it } from 'vitest';

import { Kindling } from '../src/index.js';
import { ApiError, SchemaMismatchError } from '../src/errors.js';

const here = dirname(fileURLToPath(import.meta.url));
const repoRoot = join(here, '..', '..', '..');
const BINARY = join(repoRoot, 'target', 'debug', 'kindling');

/** A fixed project root so DB routing is deterministic per test. */
const PROJECT_ROOT = '/tmp/kindling-thin-client-test/repo';

/** Track temp homes for cleanup. */
const tempHomes: string[] = [];

/** Make a fresh temp home + unique socket path and a client wired to them. */
function freshClient(overrides: Record<string, unknown> = {}) {
  const home = mkdtempSync(join(tmpdir(), 'kindling-thin-'));
  tempHomes.push(home);
  const socketPath = join(home, 'kindling.sock');
  const client = new Kindling({
    socketPath,
    projectRoot: PROJECT_ROOT,
    binaryPath: BINARY,
    connectTimeoutMs: 5000,
    ...overrides,
  });
  return { client, socketPath, home };
}

/**
 * The daemon integration tests require the built binary. When it is absent
 * (e.g. the monorepo's TS-only `pnpm -r test` job, which does not build Rust),
 * they SKIP rather than fail — a dedicated CI job builds the binary and runs
 * them. Build locally with `cargo build -p kindling --bin kindling`.
 */
const HAS_BINARY = existsSync(BINARY);
if (!HAS_BINARY) {
  console.warn(
    `[kindling] daemon binary not found at ${BINARY} — skipping live-daemon ` +
      `integration tests. Build with: cargo build -p kindling --bin kindling`,
  );
}

afterEach(() => {
  for (const home of tempHomes.splice(0)) {
    rmSync(home, { recursive: true, force: true });
  }
});

describe.skipIf(!HAS_BINARY)('Kindling thin client — warm round-trip', () => {
  it('exercises every method against a live daemon', async () => {
    const { client } = freshClient();

    // health() (also schema-version check) — first call cold-spawns the daemon.
    const health = await client.health();
    expect(typeof health.version).toBe('string');
    expect(typeof health.schemaVersion).toBe('number');
    expect(health.supportedKinds).toHaveLength(9);
    expect(health.supportedKinds[0]).toBe('tool_call');
    expect(health.supportedKinds[8]).toBe('node_error');
    expect(health.storagePath.length).toBeGreaterThan(0);
    expect(health.kindRegistry).toHaveLength(9);
    for (const entry of health.kindRegistry) {
      expect(entry.requiredFields.length).toBeGreaterThan(0);
    }
    // The binary is built with no cargo features, so this is what a release
    // daemon advertises.
    const genericEvent = health.features.filter((f) => f.name === 'generic-event');
    expect(genericEvent).toHaveLength(1);
    expect(genericEvent[0].version).toBe(1);
    expect(genericEvent[0].limits).toMatchObject({ maxPayloadBytes: 262144 });

    // openCapsule
    const capsule = await client.openCapsule({
      kind: 'session',
      intent: 'thin-client round trip',
      scopeIds: { sessionId: 's1', repoId: PROJECT_ROOT },
    });
    expect(capsule.id).toBeTruthy();
    expect(capsule.type).toBe('session');
    expect(capsule.status).toBe('open');

    // getOpenCapsule resolves the same capsule by session id
    const open = await client.getOpenCapsule('s1');
    expect(open?.id).toBe(capsule.id);

    // appendObservation (attached to the capsule, with the project header)
    const observation = await client.appendObservation(
      {
        kind: 'message',
        content: 'thin client searchable needle',
        scopeIds: { sessionId: 's1', repoId: PROJECT_ROOT },
      },
      { capsuleId: capsule.id },
    );
    expect(observation.id).toBeTruthy();
    expect(observation.content).toContain('needle');

    // retrieve surfaces the observation
    const result = await client.retrieve({
      query: 'needle',
      scopeIds: { sessionId: 's1', repoId: PROJECT_ROOT },
    });
    const hit = result.candidates.some((c) => c.entity.content.includes('needle'));
    expect(hit).toBe(true);

    // pin then unpin the observation
    const pin = await client.pin({
      targetType: 'observation',
      targetId: observation.id,
      note: 'keep me',
    });
    expect(pin.id).toBeTruthy();
    expect(pin.targetId).toBe(observation.id);
    await expect(client.unpin(pin.id)).resolves.toBeUndefined();

    // forget — append a fresh observation, redact it, and confirm it no longer
    // surfaces in retrieval.
    const forgettable = await client.appendObservation(
      {
        kind: 'message',
        content: 'thin client forgettable phrase',
        scopeIds: { sessionId: 's1', repoId: PROJECT_ROOT },
      },
      { capsuleId: capsule.id },
    );
    const beforeForget = await client.retrieve({
      query: 'forgettable',
      scopeIds: { sessionId: 's1', repoId: PROJECT_ROOT },
    });
    expect(beforeForget.candidates.some((c) => c.entity.id === forgettable.id)).toBe(true);

    await expect(client.forget(forgettable.id)).resolves.toBeUndefined();

    const afterForget = await client.retrieve({
      query: 'forgettable',
      scopeIds: { sessionId: 's1', repoId: PROJECT_ROOT },
    });
    expect(afterForget.candidates.some((c) => c.entity.id === forgettable.id)).toBe(false);

    // forgetting an unknown id → ApiError 404
    let forgetErr: unknown;
    try {
      await client.forget('does-not-exist');
    } catch (err) {
      forgetErr = err;
    }
    expect(forgetErr).toBeInstanceOf(ApiError);
    expect((forgetErr as ApiError).status).toBe(404);

    // closeCapsule
    const closed = await client.closeCapsule(capsule.id);
    expect(closed.id).toBe(capsule.id);
    expect(closed.status).toBe('closed');
  });
});

describe.skipIf(!HAS_BINARY)('Kindling thin client — auto-spawn from clean state', () => {
  it('cold-spawns the daemon on first call and succeeds', async () => {
    const { client, socketPath } = freshClient();
    expect(existsSync(socketPath)).toBe(false);

    const t0 = performance.now();
    const health = await client.health();
    const coldMs = performance.now() - t0;

    expect(health.schemaVersion).toBeGreaterThan(0);
    expect(existsSync(socketPath)).toBe(true);
    // Logged so the report can cite a real measured number.
    console.log(`[auto-spawn] cold latency: ${coldMs.toFixed(1)}ms`);
  });
});

describe.skipIf(!HAS_BINARY)('Kindling thin client — schema check', () => {
  it('throws SchemaMismatchError on a wrong expectedSchemaVersion', async () => {
    const { client } = freshClient({ expectedSchemaVersion: 999 });
    await expect(client.health()).rejects.toBeInstanceOf(SchemaMismatchError);
  });
});

describe.skipIf(!HAS_BINARY)('Kindling thin client — error mapping', () => {
  it('maps closing a nonexistent capsule to ApiError 404', async () => {
    const { client } = freshClient();
    // Warm the daemon first so this is purely an API error, not a spawn error.
    await client.health();
    let caught: unknown;
    try {
      await client.closeCapsule('does-not-exist');
    } catch (err) {
      caught = err;
    }
    expect(caught).toBeInstanceOf(ApiError);
    expect((caught as ApiError).status).toBe(404);
  });
});

describe.skipIf(!HAS_BINARY)('Kindling thin client — excludeSessionIds', () => {
  it('sends excludeSessionIds so the daemon leaves those sessions out', async () => {
    const { client } = freshClient();
    const ids: Record<string, string> = {};
    for (const sessionId of ['current', 'old-session']) {
      const observation = await client.appendObservation({
        kind: 'message',
        content: `parser error note from ${sessionId}`,
        scopeIds: { sessionId, repoId: PROJECT_ROOT },
      });
      ids[sessionId] = observation.id;
    }
    const candidateIds = (result: Awaited<ReturnType<typeof client.retrieve>>) =>
      result.candidates.map((c) => c.entity.id).sort();

    const all = await client.retrieve({
      query: 'parser error',
      scopeIds: { repoId: PROJECT_ROOT },
    });
    expect(candidateIds(all)).toEqual([ids['current'], ids['old-session']].sort());

    const prior = await client.retrieve({
      query: 'parser error',
      scopeIds: { repoId: PROJECT_ROOT },
      excludeSessionIds: ['current'],
    });
    expect(candidateIds(prior)).toEqual([ids['old-session']]);
  });
});

describe('sessionStartContext source', () => {
  /** A stub daemon on a Unix socket that records each request body. */
  async function stubDaemon() {
    const home = mkdtempSync(join(tmpdir(), 'kindling-thin-stub-'));
    tempHomes.push(home);
    const socketPath = join(home, 'stub.sock');
    const bodies: string[] = [];
    const server = createServer((req, res) => {
      const chunks: Buffer[] = [];
      req.on('data', (c: Buffer) => chunks.push(c));
      req.on('end', () => {
        bodies.push(Buffer.concat(chunks).toString('utf8'));
        res.writeHead(200, { 'content-type': 'application/json' });
        res.end(JSON.stringify({ additionalContext: null }));
      });
    });
    await new Promise<void>((resolve) => server.listen(socketPath, resolve));
    const client = new Kindling({ socketPath, projectRoot: PROJECT_ROOT, autoSpawn: false });
    return { client, bodies, close: () => new Promise((r) => server.close(r)) };
  }

  it('sends source when given and omits it otherwise', async () => {
    const { client, bodies, close } = await stubDaemon();
    try {
      await client.sessionStartContext();
      await client.sessionStartContext(5);
      await client.sessionStartContext(5, {});
      await client.sessionStartContext(5, { source: 'compact' });
      await client.sessionStartContext(undefined, { source: 'resume' });
    } finally {
      await close();
    }
    const scopeIds = { repoId: PROJECT_ROOT };
    expect(bodies.map((b) => JSON.parse(b) as unknown)).toEqual([
      { scopeIds },
      { scopeIds, maxResults: 5 },
      { scopeIds, maxResults: 5 },
      { scopeIds, maxResults: 5, source: 'compact' },
      { scopeIds, source: 'resume' },
    ]);
    // Without a source the body is byte-identical to before the option existed.
    expect(bodies[1]).toBe(JSON.stringify({ scopeIds, maxResults: 5 }));
  });
});

describe.skipIf(!HAS_BINARY)('sessionStartContext source — live daemon', () => {
  it('adds the latest summary for compact and resume only', async () => {
    const { client } = freshClient();
    const capsule = await client.openCapsule({
      kind: 'pocketflow_node',
      intent: 'work',
      scopeIds: { repoId: PROJECT_ROOT },
    });
    await client.closeCapsule(capsule.id, {
      generateSummary: true,
      summaryContent: 'delivered the change',
      confidence: 0.9,
    });
    await client.appendObservation({
      kind: 'message',
      content: 'investigated the parser bug',
      scopeIds: { repoId: PROJECT_ROOT },
    });

    const plain = await client.sessionStartContext(5);
    expect(plain).toContain('## Recent Activity');
    expect(plain).not.toContain('## Session Summary');
    expect(await client.sessionStartContext(5, { source: 'startup' })).toBe(plain);
    for (const source of ['compact', 'resume'] as const) {
      expect(await client.sessionStartContext(5, { source })).toBe(
        `${plain}\n## Session Summary\ndelivered the change`,
      );
    }
  });
});

describe('@eddacraft/kindling package — no native modules', () => {
  it('declares zero native dependencies', () => {
    const pkg = JSON.parse(readFileSync(join(here, '..', 'package.json'), 'utf8')) as {
      dependencies?: Record<string, string>;
      devDependencies?: Record<string, string>;
    };
    const deps = { ...pkg.dependencies, ...pkg.devDependencies };
    const native = ['better-sqlite3', 'sqlite3', 'node-gyp', 'bindings', 'sql.js'];
    for (const name of native) {
      expect(deps[name], `${name} must not be a dependency`).toBeUndefined();
    }
    // There must be no runtime dependencies at all.
    expect(Object.keys(pkg.dependencies ?? {})).toHaveLength(0);
  });
});

describe('projectRoot wire identity', () => {
  it('sends lossless ASCII roots raw and hex-encodes roots with padding, control bytes or UTF-8', async () => {
    const home = mkdtempSync(join(tmpdir(), 'kindling-wire-root-'));
    tempHomes.push(home);
    const socketPath = join(home, 'kindling.sock');
    let connections = 0;
    const seen: { raw?: string; hex?: string }[] = [];
    const server = createServer((req, res) => {
      req.resume();
      req.on('end', () => {
        seen.push({
          raw: req.headers['x-kindling-project'] as string | undefined,
          hex: req.headers['x-kindling-project-hex'] as string | undefined,
        });
        res.writeHead(200, { 'content-type': 'application/json' });
        res.end(JSON.stringify({ additionalContext: null }));
      });
    });
    server.on('connection', () => {
      connections += 1;
    });
    await new Promise<void>((resolve) => server.listen(socketPath, resolve));
    try {
      const roots = [
        '/tmp/plain/my repo',
        '/tmp/trailing ',
        ' /tmp/leading',
        '/tmp/tab\t',
        '/tmp/cr\r',
        '/tmp/lf\n',
        '/tmp/ümlaut-日本語',
      ];
      for (const projectRoot of roots) {
        const client = new Kindling({ socketPath, projectRoot, autoSpawn: false });
        await client.sessionStartContext();
      }
      expect(seen[0]).toEqual({ raw: '/tmp/plain/my repo', hex: undefined });
      for (let i = 1; i < roots.length; i += 1) {
        expect(seen[i]?.raw).toBeUndefined();
        expect(Buffer.from(seen[i]?.hex ?? '', 'hex').toString('utf8')).toBe(roots[i]);
      }

      for (const invalid of ['', '/tmp/with\0nul']) {
        const bad = new Kindling({ socketPath, projectRoot: invalid, autoSpawn: false });
        await expect(bad.sessionStartContext()).rejects.toThrow(/x-kindling-project/);
      }
      expect(connections).toBe(roots.length);
    } finally {
      await new Promise((r) => server.close(r));
    }
  });
});

describe('error bodies (GH-677)', () => {
  /** A stub daemon on a Unix socket that answers every request with one response. */
  async function stubDaemon(status: number, contentType: string, body: string) {
    const home = mkdtempSync(join(tmpdir(), 'kindling-thin-stub-'));
    tempHomes.push(home);
    const socketPath = join(home, 'stub.sock');
    const server = createServer((req, res) => {
      req.resume();
      req.on('end', () => {
        res.writeHead(status, { 'content-type': contentType });
        res.end(body);
      });
    });
    await new Promise<void>((resolve) => server.listen(socketPath, resolve));
    const client = new Kindling({ socketPath, projectRoot: PROJECT_ROOT, autoSpawn: false });
    return { client, close: () => new Promise((r) => server.close(r)) };
  }

  async function caught(status: number, contentType: string, body: string): Promise<ApiError> {
    const { client, close } = await stubDaemon(status, contentType, body);
    try {
      await client.closeCapsule('c1');
    } catch (err) {
      expect(err).toBeInstanceOf(ApiError);
      return err as ApiError;
    } finally {
      await close();
    }
    throw new Error('expected an ApiError');
  }

  it('reads the message from a JSON error body', async () => {
    const err = await caught(
      415,
      'application/json',
      JSON.stringify({ error: 'Expected request with `Content-Type: application/json`' }),
    );
    expect(err.status).toBe(415);
    expect(err.message).toBe(
      'daemon returned 415: Expected request with `Content-Type: application/json`',
    );
  });

  it('keeps a text/plain body from an older daemon as the message', async () => {
    const err = await caught(
      422,
      'text/plain; charset=utf-8',
      'Failed to deserialize the JSON body',
    );
    expect(err.status).toBe(422);
    expect(err.message).toBe('daemon returned 422: Failed to deserialize the JSON body');
  });

  it('falls back to the status for an empty body', async () => {
    const err = await caught(404, 'text/plain', '');
    expect(err.status).toBe(404);
    expect(err.message).toBe('daemon returned 404: HTTP 404');
  });
});
