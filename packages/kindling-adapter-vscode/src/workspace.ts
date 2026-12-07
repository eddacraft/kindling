/**
 * Per-document workspace routing for the editor extension.
 *
 * File saves must land in the kindling project that contains the file, not
 * the first workspace folder. Files outside every folder are skipped so they
 * cannot mix into another project's memory.
 *
 * A workspace folder is not itself the project: it is resolved to a project
 * root with the rule every integration shares (`resolveProjectRoot`, #344),
 * so a folder that is a git subdirectory, or a symlink, lands in the same
 * project database as the Claude Code hooks and the CLI.
 */

import { isAbsolute, relative, resolve, sep } from 'node:path';

import { resolveProjectRoot } from '@eddacraft/kindling';
import type { Kindling, RetrieveResult } from '@eddacraft/kindling';

import {
  EditorSessionManager,
  type EditorEventResult,
  type EditorSessionContext,
  type EditorSessionEndSignals,
} from './session.js';

/**
 * Return the workspace folder that contains `filePath`, or `undefined` when
 * the file sits outside every folder. Nested folders pick the longest match
 * (the same rule as VS Code's `workspace.getWorkspaceFolder`). A sibling
 * path that merely shares a prefix is not a match.
 */
export function resolveWorkspaceRoot(
  filePath: string,
  workspaceFolders: readonly string[],
): string | undefined {
  const file = resolve(filePath);
  let best: string | undefined;
  let bestResolvedLength = -1;

  for (const folder of workspaceFolders) {
    const root = resolve(folder);
    if (!isPathInside(file, root)) {
      continue;
    }
    if (root.length > bestResolvedLength) {
      best = folder;
      bestResolvedLength = root.length;
    }
  }

  return best;
}

function isPathInside(filePath: string, folder: string): boolean {
  const rel = relative(folder, filePath);
  if (rel === '') {
    return true;
  }
  if (isAbsolute(rel) || rel === '..' || rel.startsWith(`..${sep}`)) {
    return false;
  }
  return true;
}

/**
 * Signals used to close editor capsules when the extension deactivates.
 *
 * There is deliberately no summary. Fixed placeholder text says nothing
 * about the work done, and as the newest closed-capsule summary in the repo
 * it would become retrieval's current summary and hide a real one written
 * by another integration (#364).
 */
export const DEACTIVATE_CLOSE_SIGNALS: EditorSessionEndSignals = {
  reason: 'extension_deactivate',
};

/** Builds a {@link Kindling} client for a workspace folder, or unscoped. */
export type KindlingFactory = (projectRoot?: string) => Kindling;

/** Options for {@link WorkspaceCapture}. */
export interface WorkspaceCaptureOptions {
  sessionId: string;
  intent?: string;
  createKindling: KindlingFactory;
  /**
   * Maps a workspace folder to its project root. Default:
   * `resolveProjectRoot` from `@eddacraft/kindling`.
   */
  resolveRoot?: (folder: string) => string;
}

interface ProjectHandle {
  kindling: Kindling;
  manager: EditorSessionManager;
}

/**
 * Routes editor capture to one Kindling client and session per project root.
 * Each workspace folder is resolved to its project root once, and folders
 * that resolve to the same root share one client and one session capsule.
 * Distinct roots are distinct kindling projects (`X-Kindling-Project`), so a
 * multi-root window does not write every save into the first folder's store.
 */
export class WorkspaceCapture {
  private readonly projects = new Map<string, ProjectHandle>();
  private readonly roots = new Map<string, string>();
  private readonly sessionId: string;
  private readonly intent: string;
  private readonly createKindling: KindlingFactory;
  private readonly resolveRoot: (folder: string) => string;

  constructor(options: WorkspaceCaptureOptions) {
    this.sessionId = options.sessionId;
    this.intent = options.intent ?? 'VS Code editor session';
    this.createKindling = options.createKindling;
    this.resolveRoot = options.resolveRoot ?? resolveProjectRoot;
  }

  /**
   * Project root for a workspace folder, resolved on first use and cached
   * for the life of this capture.
   */
  rootFor(folder: string): string {
    let root = this.roots.get(folder);
    if (root === undefined) {
      root = this.resolveRoot(folder);
      this.roots.set(folder, root);
    }
    return root;
  }

  /** Kindling client for the project root `repoId`, creating one if needed. */
  kindlingFor(repoId?: string): Kindling {
    return this.handle(repoId).kindling;
  }

  /**
   * Search memory for the project root `repoId` (see {@link rootFor}),
   * across every session.
   *
   * The scope is the repo only. This window's session id is deliberately
   * left out: it changes on every VS Code start, and scope filters are
   * ANDed, so including it would hide earlier editor sessions and anything
   * the CLI, Claude Code hooks or OpenCode captured in the same repo (#312).
   * This matches `kindling search`, which defaults to the repo scope.
   */
  async search(query: string, repoId?: string, maxCandidates = 10): Promise<RetrieveResult> {
    return this.kindlingFor(repoId).retrieve({
      query,
      scopeIds: repoId ? { repoId } : {},
      maxCandidates,
    });
  }

  /**
   * Open (or reuse) the editor session capsule for the project root `repoId`
   * (see {@link rootFor}).
   */
  async ensureSession(repoId?: string): Promise<EditorSessionContext> {
    return this.handle(repoId).manager.onSessionStart({
      sessionId: this.sessionId,
      intent: this.intent,
      repoId,
    });
  }

  /**
   * Record a file save against the project root of the workspace folder
   * that contains it.
   *
   * Returns `{ skipped: true, error: 'outside workspace' }` when the file
   * is not inside any of `workspaceFolders`; no folder is resolved then.
   */
  async captureSave(
    filePath: string,
    workspaceFolders: readonly string[],
    timestamp?: number,
  ): Promise<EditorEventResult> {
    const folder = resolveWorkspaceRoot(filePath, workspaceFolders);
    if (!folder) {
      return { skipped: true, error: 'outside workspace' };
    }
    const repoId = this.rootFor(folder);

    await this.ensureSession(repoId);
    return this.handle(repoId).manager.onFileSave({
      sessionId: this.sessionId,
      filePath,
      repoId,
      timestamp,
      ensureSession: true,
    });
  }

  /** Close every session this capture started. */
  async closeAll(signals?: EditorSessionEndSignals): Promise<void> {
    const handles = [...this.projects.values()];
    this.projects.clear();
    for (const handle of handles) {
      if (handle.manager.isSessionActive(this.sessionId)) {
        await handle.manager.onSessionEnd(this.sessionId, signals);
      }
    }
  }

  /**
   * Close every session this capture started, as the extension does on
   * deactivate: no summary is written (see {@link DEACTIVATE_CLOSE_SIGNALS}).
   */
  async closeOnDeactivate(): Promise<void> {
    await this.closeAll(DEACTIVATE_CLOSE_SIGNALS);
  }

  /** Session ids with an open capsule in any workspace. */
  getActiveSessions(): string[] {
    const ids = new Set<string>();
    for (const handle of this.projects.values()) {
      for (const id of handle.manager.getActiveSessions()) {
        ids.add(id);
      }
    }
    return [...ids];
  }

  private handle(repoId?: string): ProjectHandle {
    const key = repoId ?? '';
    let existing = this.projects.get(key);
    if (existing) {
      return existing;
    }

    const kindling = this.createKindling(repoId);
    existing = {
      kindling,
      manager: new EditorSessionManager(kindling),
    };
    this.projects.set(key, existing);
    return existing;
  }
}
