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

/** OpenCode 2.5.1's built-in shell tool name; its executions are captured as commands. */
const SHELL_TOOL = 'shell';

/** How long the thin client waits for the daemon to become reachable. */
const CONNECT_TIMEOUT_MS = 3000;

/** Upper bound on queued background captures when the daemon is slow or hung. */
const MAX_PENDING_CAPTURES = 256;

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
  if (typeof record.output === 'object' && record.output !== null) {
    const out = record.output as Record<string, unknown>;
    if (typeof out.stdout === 'string') return out.stdout;
    if (typeof out.output === 'string') return out.output;
  }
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

/** Structured fields extracted from OpenCode 2.5.1's `shell` tool result. */
interface ShellResultFields {
  exitCode?: number | null;
  stdout?: string;
  stderr?: string;
}

function readExitCode(value: unknown): number | null | undefined {
  if (typeof value === 'number' && Number.isFinite(value)) return value;
  if (value === null) return null;
  return undefined;
}

function extractShellResult(result: unknown): ShellResultFields {
  if (typeof result === 'string') {
    return { stdout: result };
  }
  if (typeof result !== 'object' || result === null) {
    return {};
  }
  const record = result as Record<string, unknown>;
  let exitCode: number | null | undefined;
  let stdout: string | undefined;
  let stderr: string | undefined;

  if (typeof record.output === 'object' && record.output !== null) {
    const out = record.output as Record<string, unknown>;
    exitCode = readExitCode(out.exitCode);
    if (typeof out.stdout === 'string') stdout = out.stdout;
    else if (typeof out.output === 'string') stdout = out.output;
    if (typeof out.stderr === 'string') stderr = out.stderr;
  } else if (typeof record.output === 'string') {
    stdout = record.output;
  }

  if (exitCode === undefined) {
    exitCode = readExitCode(record.exitCode);
  }
  if (stdout === undefined && typeof record.stdout === 'string') {
    stdout = record.stdout;
  }
  if (stderr === undefined && typeof record.stderr === 'string') {
    stderr = record.stderr;
  }
  return { exitCode, stdout, stderr };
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
 * The shell tool (`shell`) becomes a {@link CommandEvent}; every other tool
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
    const shell = extractShellResult(event.result);
    // OpenCode 2.5.1 exposes the process exit code in `result.output.exitCode`
    // (a number, or `null` for a backgrounded process). `status: "completed"`
    // only means the tool returned, so never synthesize exit code 0 when no
    // exit code was reported.
    const exitCode = shell.exitCode !== undefined ? shell.exitCode : isError ? 1 : undefined;
    const commandEvent: CommandEvent = {
      type: 'command',
      timestamp,
      sessionId,
      command,
      exitCode,
      stdout: isError ? undefined : (shell.stdout ?? toolResultText(event.result)),
      stderr: error ?? shell.stderr,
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
 * Bounded, sequential background queue for `execute.after` captures.
 *
 * OpenCode awaits `execute.after` before completing the observed tool, so
 * daemon I/O must stay off that critical path. Enqueueing is synchronous and
 * drops excess events once `maxPending` is reached so an unresponsive daemon
 * neither stalls tools nor grows memory without bound.
 */
export class BoundedCaptureQueue {
  private readonly pending: Array<() => Promise<void>> = [];
  private draining = false;
  private stopped = false;

  constructor(private readonly maxPending: number = MAX_PENDING_CAPTURES) {}

  get size(): number {
    return this.pending.length;
  }

  enqueue(task: () => Promise<void>): boolean {
    if (this.stopped || this.pending.length >= this.maxPending) {
      return false;
    }
    this.pending.push(task);
    if (!this.draining) {
      void this.drain();
    }
    return true;
  }

  stop(): void {
    this.stopped = true;
    this.pending.length = 0;
  }

  private async drain(): Promise<void> {
    this.draining = true;
    try {
      while (!this.stopped) {
        const next = this.pending.shift();
        if (!next) break;
        try {
          await next();
        } catch {
          // A capture failure must never break or slow the tool it observes.
        }
      }
    } finally {
      this.draining = false;
    }
  }
}

/**
 * The plugin's default export, read by OpenCode's runtime.
 *
 * `setup` builds one {@link SessionManager} over a {@link Kindling} thin client
 * scoped to this plugin's project directory, then registers the tool hook and
 * lifecycle subscription. It returns a cleanup that aborts the subscription and
 * stops the background capture queue.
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
    const queue = new BoundedCaptureQueue();

    await ctx.tool?.hook('execute.after', (raw) => {
      queue.enqueue(async () => {
        await captureToolEvent(manager, raw, repoId);
      });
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

    return () => {
      controller.abort();
      queue.stop();
    };
  },
};

export default plugin;
