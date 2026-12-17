/**
 * OpenCode plugin glue — wires OpenCode v2's plugin API to the kindling
 * {@link SessionManager}, capturing tool calls and shell commands into local
 * memory through the daemon-backed thin client.
 *
 * This file is the esbuild entry point for the single-file plugin bundle that
 * `kindling init --opencode` installs at `~/.config/opencode/plugins/kindling.js`.
 * It is intentionally dependency-light: the bundle inlines this adapter and the
 * thin client, leaving only `node:*` builtins (provided by OpenCode's Bun
 * runtime) external.
 *
 * OpenCode v2 plugin contract (verified against OpenCode 2.5.1 docs/source):
 *
 * - A plugin is a single JS/TS module whose default export is an object with
 *   `id` and `setup(ctx)`. `Plugin.define` from `@opencode/plugin` is type
 *   sugar only; the runtime reads `id` and `setup` off the default export, so a
 *   plain object works and keeps this bundle free of an OpenCode import.
 * - Discovery (user scope): `~/.config/opencode/plugins/*.js`.
 * - `ctx.tool.hook("execute.after", cb)` fires after each tool execution with
 *   `{ tool, sessionID, input, status, result, error? }`. `status` is
 *   `"completed"` or `"error"`.
 * - `ctx.event.subscribe({ types, signal })` streams server events (payload
 *   under `event.data`), including `session.created` and `session.deleted` —
 *   OpenCode v2 has no dedicated session start/end *hook*; these events are
 *   the lifecycle signal.
 */

import { Kindling } from '@eddacraft/kindling';
import type { CommandEvent, OpenCodeEvent, ToolCallEvent } from './events.js';
import { SessionManager } from './session.js';

/** OpenCode's shell tool name; its executions are captured as commands. */
const SHELL_TOOL = 'bash';

/** How long the thin client waits for the daemon to become reachable. */
const CONNECT_TIMEOUT_MS = 3000;

/**
 * The subset of OpenCode's plugin context the glue reads. Kept structural and
 * minimal so the bundle does not depend on the `@opencode/plugin` types.
 */
export interface OpenCodePluginContext {
  location?: {
    directory?: string;
    project?: { id?: string; directory?: string; canonical?: string };
  };
  tool?: {
    hook(
      name: string,
      callback: (event: OpenCodeExecuteAfterEvent) => Promise<void> | void,
    ): Promise<unknown>;
  };
  event?: {
    subscribe(options: {
      types?: string[];
      signal?: AbortSignal;
    }): AsyncIterable<OpenCodeLifecycleEvent>;
  };
}

/** The `execute.after` tool event shape OpenCode hands the hook. */
export interface OpenCodeExecuteAfterEvent {
  tool: string;
  sessionID?: string;
  input?: Record<string, unknown>;
  args?: Record<string, unknown>;
  status?: string;
  result?: unknown;
  error?: unknown;
}

/** A server lifecycle event from `ctx.event.subscribe`. */
export interface OpenCodeLifecycleEvent {
  type?: string;
  data?: {
    sessionID?: string;
    title?: string;
    location?: { directory?: string };
    directory?: string;
  };
}

/**
 * Extract the human-readable text of an OpenCode tool result.
 *
 * Results arrive either as `{ output: string }` (the shell tool) or as
 * `{ content: Array<{ text } | { type, text }> }` (structured tool output).
 * A result that is already a string is returned as-is.
 */
export function toolResultText(result: unknown): string | undefined {
  if (typeof result === 'string') return result;
  if (typeof result !== 'object' || result === null) return undefined;
  const record = result as Record<string, unknown>;
  if (typeof record.output === 'string') return record.output;
  if (Array.isArray(record.content)) {
    const parts: string[] = [];
    for (const block of record.content) {
      if (block !== null && typeof block === 'object') {
        const text = (block as Record<string, unknown>).text;
        if (typeof text === 'string') parts.push(text);
      }
    }
    if (parts.length > 0) return parts.join('');
  }
  return undefined;
}

/** Extract a message from an error value of unknown shape. */
export function errorMessage(error: unknown): string | undefined {
  if (typeof error === 'string') return error;
  if (typeof error !== 'object' || error === null) return undefined;
  const message = (error as Record<string, unknown>).message;
  if (typeof message === 'string') return message;
  return undefined;
}

/**
 * Map an OpenCode `execute.after` tool event to an adapter event.
 *
 * The shell tool (`bash`) becomes a {@link CommandEvent}; every other tool
 * becomes a {@link ToolCallEvent}. Returns `null` when the event cannot be
 * attributed (no session ID) or carries nothing capturable.
 */
export function mapExecuteAfterEvent(
  event: OpenCodeExecuteAfterEvent,
  options: { repoId?: string; timestamp?: number } = {},
): OpenCodeEvent | null {
  const sessionId = event.sessionID;
  if (typeof sessionId !== 'string' || sessionId.length === 0) return null;

  const tool = typeof event.tool === 'string' ? event.tool : '';
  const input = event.input ?? event.args;
  const timestamp = options.timestamp ?? Date.now();
  const repoId = options.repoId;
  const isError = event.status === 'error';
  // `execute.after` settles a call; treat "completed"/missing as done, "error"
  // as failed, and any other status (queued/running) as not yet capturable.
  const isDone = event.status === undefined || event.status === 'completed';
  if (!isDone && !isError) return null;
  const error = errorMessage(event.error);

  if (tool === SHELL_TOOL) {
    const command =
      typeof input === 'object' && input !== null
        ? (input as Record<string, unknown>).command
        : undefined;
    if (typeof command !== 'string' || command.length === 0) return null;
    const commandEvent: CommandEvent = {
      type: 'command',
      timestamp,
      sessionId,
      command,
      // `execute.after` does not expose the shell exit code; a failed call is
      // the only signal. The output is captured regardless.
      exitCode: isError ? 1 : 0,
      stdout: isError ? undefined : toolResultText(event.result),
      stderr: error,
    };
    if (repoId) commandEvent.repoId = repoId;
    return commandEvent;
  }

  if (tool.length === 0) return null;
  const toolEvent: ToolCallEvent = {
    type: 'tool_call',
    timestamp,
    sessionId,
    toolName: tool,
    args: (input as Record<string, unknown> | undefined) ?? {},
    result: isError ? undefined : toolResultText(event.result),
    error,
  };
  if (repoId) toolEvent.repoId = repoId;
  return toolEvent;
}

/** The project directory the plugin was loaded for, if OpenCode exposes it. */
export function resolvePluginDirectory(ctx: OpenCodePluginContext): string | undefined {
  const project = ctx.location?.project;
  const canonical = project?.canonical;
  if (typeof canonical === 'string' && canonical.length > 0) return canonical;
  const directory = ctx.location?.directory;
  if (typeof directory === 'string' && directory.length > 0) return directory;
  return undefined;
}

/**
 * Open the session's capsule on first sight (lazy), so a session that emits
 * tool events before (or without) a `session.created` event still captures.
 */
export async function ensureSession(
  manager: SessionManager,
  sessionId: string,
  repoId?: string,
): Promise<void> {
  if (manager.isSessionActive(sessionId)) return;
  await manager.onSessionStart({ sessionId, repoId });
}

/**
 * Capture a single `execute.after` tool event through the manager: map it to an
 * adapter event, lazily open the session's capsule, and append the observation.
 * Returns `false` when the event was not capturable (e.g. no session ID).
 */
export async function captureToolEvent(
  manager: SessionManager,
  raw: OpenCodeExecuteAfterEvent,
  repoId?: string,
): Promise<boolean> {
  const event = mapExecuteAfterEvent(raw, { repoId });
  if (!event) return false;
  await ensureSession(manager, event.sessionId, repoId);
  await manager.onEvent(event);
  return true;
}

/**
 * Best-effort session lifecycle handler. A user-scope plugin sees events for
 * every location, so `session.created` is scoped to this plugin's directory;
 * `session.deleted` carries no location and simply no-ops for sessions this
 * plugin never tracked (the manager throws for unknown sessions, which is
 * swallowed).
 */
export async function handleLifecycle(
  event: OpenCodeLifecycleEvent,
  manager: SessionManager,
  repoId?: string,
): Promise<void> {
  const data = event.data ?? {};
  const sessionID = data.sessionID;
  if (typeof sessionID !== 'string' || sessionID.length === 0) return;

  if (event.type === 'session.created') {
    const directory = data.location?.directory ?? data.directory;
    if (repoId && directory && directory !== repoId) return;
    const intent = typeof data.title === 'string' && data.title.length > 0 ? data.title : undefined;
    await manager.onSessionStart({ sessionId: sessionID, repoId, intent });
    return;
  }

  if (event.type === 'session.deleted') {
    await manager.onSessionEnd(sessionID, { reason: 'deleted' });
  }
}

/**
 * The plugin's default export, read by OpenCode's runtime.
 *
 * `setup` builds one {@link SessionManager} over a {@link Kindling} thin client
 * scoped to this plugin's project directory, then registers the tool hook and
 * lifecycle subscription. It returns a cleanup that aborts the subscription.
 */
const plugin = {
  id: 'kindling',
  async setup(ctx: OpenCodePluginContext): Promise<() => void> {
    const repoId = resolvePluginDirectory(ctx);
    const kindling = new Kindling({
      projectRoot: repoId,
      connectTimeoutMs: CONNECT_TIMEOUT_MS,
    });
    const manager = new SessionManager(kindling);

    await ctx.tool?.hook('execute.after', async (raw) => {
      try {
        await captureToolEvent(manager, raw, repoId);
      } catch {
        // A capture failure must never break or slow the tool it observes.
      }
    });

    const controller = new AbortController();
    void (async () => {
      try {
        for await (const event of ctx.event?.subscribe({
          types: ['session.created', 'session.deleted'],
          signal: controller.signal,
        }) ?? []) {
          await handleLifecycle(event, manager, repoId).catch(() => {});
        }
      } catch {
        // Subscription teardown or an unavailable API — the tool hook still
        // captures; the lifecycle subscription is best-effort.
      }
    })();

    return () => controller.abort();
  },
};

export default plugin;
