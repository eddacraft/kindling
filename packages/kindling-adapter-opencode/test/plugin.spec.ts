/**
 * Tests for the OpenCode plugin glue: the pure event mapping plus a live-daemon
 * round-trip through `captureToolEvent` (what `ctx.tool.hook("execute.after")`
 * calls) into a searchable capsule.
 *
 * The live cases stand up the debug `kindling` binary (cargo build -p kindling
 * --bin kindling → target/debug/kindling) and SKIP when it is absent, matching
 * the other adapter specs.
 */

import { existsSync, mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

import { describe, it, expect, afterEach } from 'vitest';

import { Kindling } from '@eddacraft/kindling';
import { SessionManager } from '../src/opencode/session.js';
import {
  captureToolEvent,
  errorMessage,
  handleLifecycle,
  mapExecuteAfterEvent,
  resolvePluginDirectory,
  toolResultText,
} from '../src/opencode/plugin.js';

const here = dirname(fileURLToPath(import.meta.url));
const repoRoot = join(here, '..', '..', '..');
const BINARY = join(repoRoot, 'target', 'debug', 'kindling');
const HAS_BINARY = existsSync(BINARY);

if (!HAS_BINARY) {
  console.warn(
    `[opencode-adapter] daemon binary not found at ${BINARY} — skipping live-daemon ` +
      `plugin tests. Build with: cargo build -p kindling --bin kindling`,
  );
}

const PROJECT_ROOT = '/tmp/kindling-opencode-plugin-test/repo';

describe('toolResultText', () => {
  it('returns a plain string result unchanged', () => {
    expect(toolResultText('hello')).toBe('hello');
  });

  it('reads the { output } field of a shell result', () => {
    expect(toolResultText({ output: 'exit code 0\n' })).toBe('exit code 0\n');
  });

  it('joins { content: [{ text }] } blocks', () => {
    expect(toolResultText({ content: [{ type: 'text', text: 'a' }, { text: 'b' }] })).toBe('ab');
  });

  it('returns undefined for an unshapeable result', () => {
    expect(toolResultText({ foo: 1 })).toBeUndefined();
    expect(toolResultText(42)).toBeUndefined();
    expect(toolResultText(null)).toBeUndefined();
  });
});

describe('errorMessage', () => {
  it('reads a string error', () => {
    expect(errorMessage('boom')).toBe('boom');
  });

  it('reads the { message } field', () => {
    expect(errorMessage({ message: 'denied' })).toBe('denied');
  });

  it('returns undefined for an unshapeable error', () => {
    expect(errorMessage({ code: 3 })).toBeUndefined();
    expect(errorMessage(undefined)).toBeUndefined();
  });
});

describe('mapExecuteAfterEvent', () => {
  it('maps the shell tool to a command event', () => {
    const event = mapExecuteAfterEvent(
      {
        tool: 'bash',
        sessionID: 's1',
        input: { command: 'git status' },
        status: 'completed',
        result: { output: 'On branch main\n' },
      },
      { repoId: '/repo', timestamp: 1000 },
    );
    expect(event).toMatchObject({
      type: 'command',
      timestamp: 1000,
      sessionId: 's1',
      repoId: '/repo',
      command: 'git status',
      exitCode: 0,
      stdout: 'On branch main\n',
    });
  });

  it('maps a failed shell call with a non-zero exit code and error', () => {
    const event = mapExecuteAfterEvent(
      {
        tool: 'bash',
        sessionID: 's1',
        input: { command: 'false' },
        status: 'error',
        result: { output: '' },
        error: { message: 'non-zero exit' },
      },
      { timestamp: 2000 },
    );
    expect(event).toMatchObject({
      type: 'command',
      sessionId: 's1',
      command: 'false',
      exitCode: 1,
      stderr: 'non-zero exit',
    });
  });

  it('maps any other tool to a tool_call event', () => {
    const event = mapExecuteAfterEvent(
      {
        tool: 'read',
        sessionID: 's1',
        input: { filePath: 'src/a.ts' },
        status: 'completed',
        result: { content: [{ type: 'text', text: 'line 1\n' }] },
      },
      { repoId: '/repo' },
    );
    expect(event).toMatchObject({
      type: 'tool_call',
      sessionId: 's1',
      repoId: '/repo',
      toolName: 'read',
      args: { filePath: 'src/a.ts' },
      result: 'line 1\n',
    });
  });

  it('captures a failed tool call with an error message', () => {
    const event = mapExecuteAfterEvent({
      tool: 'write',
      sessionID: 's1',
      input: { filePath: 'x' },
      status: 'error',
      error: { message: 'read-only' },
    });
    expect(event).toMatchObject({
      type: 'tool_call',
      toolName: 'write',
      error: 'read-only',
    });
  });

  it('returns null when there is no session ID', () => {
    expect(mapExecuteAfterEvent({ tool: 'read', input: {} })).toBeNull();
  });

  it('returns null for an empty shell command', () => {
    expect(
      mapExecuteAfterEvent({ tool: 'bash', sessionID: 's1', input: { command: '' } }),
    ).toBeNull();
  });

  it('returns null for a not-yet-settled tool call', () => {
    expect(
      mapExecuteAfterEvent({ tool: 'read', sessionID: 's1', status: 'queued', result: {} }),
    ).toBeNull();
  });

  it('still captures a tool call whose result carries no text', () => {
    const event = mapExecuteAfterEvent({ tool: 'read', sessionID: 's1', status: 'completed' });
    expect(event).toMatchObject({ type: 'tool_call', toolName: 'read', result: undefined });
  });
});

describe('resolvePluginDirectory', () => {
  it('prefers the canonical project root', () => {
    expect(
      resolvePluginDirectory({
        location: { directory: '/work/repo', project: { canonical: '/work/repo-canonical' } },
      }),
    ).toBe('/work/repo-canonical');
  });

  it('falls back to the location directory', () => {
    expect(resolvePluginDirectory({ location: { directory: '/work/repo' } })).toBe('/work/repo');
  });

  it('returns undefined without a location', () => {
    expect(resolvePluginDirectory({})).toBeUndefined();
  });
});

describe('captureToolEvent (live daemon)', () => {
  const tempHomes: string[] = [];
  const clients: Kindling[] = [];

  function freshClient(): Kindling {
    const home = mkdtempSync(join(tmpdir(), 'kindling-oc-plugin-'));
    tempHomes.push(home);
    const client = new Kindling({
      socketPath: join(home, 'kindling.sock'),
      projectRoot: PROJECT_ROOT,
      binaryPath: BINARY,
      connectTimeoutMs: 5000,
    });
    clients.push(client);
    return client;
  }

  afterEach(() => {
    for (const home of tempHomes.splice(0)) {
      rmSync(home, { recursive: true, force: true });
    }
    clients.length = 0;
  });

  it.skipIf(!HAS_BINARY)('captures a shell command and a tool call into search', async () => {
    const client = freshClient();
    const manager = new SessionManager(client);

    await captureToolEvent(
      manager,
      {
        tool: 'bash',
        sessionID: 's1',
        input: { command: 'echo pluginroundtrip' },
        status: 'completed',
        result: { output: 'pluginroundtrip\n' },
      },
      PROJECT_ROOT,
    );
    await captureToolEvent(
      manager,
      {
        tool: 'read',
        sessionID: 's1',
        input: { filePath: 'src/a.ts' },
        status: 'completed',
        result: { content: [{ type: 'text', text: 'distincttoolneedle contents' }] },
      },
      PROJECT_ROOT,
    );

    const hits = await client.retrieve({
      query: 'pluginroundtrip',
      scopeIds: { sessionId: 's1', repoId: PROJECT_ROOT },
    });
    expect(hits.candidates.some((c) => c.entity.content.includes('pluginroundtrip'))).toBe(true);

    const toolHits = await client.retrieve({
      query: 'distincttoolneedle',
      scopeIds: { sessionId: 's1', repoId: PROJECT_ROOT },
    });
    expect(toolHits.candidates.some((c) => c.entity.content.includes('distincttoolneedle'))).toBe(
      true,
    );
  });

  it.skipIf(!HAS_BINARY)('closes the capsule on session.deleted', async () => {
    const client = freshClient();
    const manager = new SessionManager(client);
    await captureToolEvent(
      manager,
      {
        tool: 'read',
        sessionID: 's1',
        input: { filePath: 'x' },
        status: 'completed',
        result: { content: [{ type: 'text', text: 'hello' }] },
      },
      PROJECT_ROOT,
    );

    await handleLifecycle({ type: 'session.deleted', data: { sessionID: 's1' } }, manager);

    expect(manager.isSessionActive('s1')).toBe(false);
    const open = await client.getOpenCapsule('s1');
    expect(open).toBeNull();
  });
});
