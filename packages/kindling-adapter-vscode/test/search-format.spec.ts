/**
 * Unit tests for the Search Memory output formatter.
 *
 * Pure: no daemon and no VS Code host.
 */

import { describe, it, expect } from 'vitest';

import type {
  CandidateResult,
  Observation,
  PinResult,
  RetrieveResult,
  Summary,
} from '@eddacraft/kindling';

import { formatSearchResult } from '../src/search-format.js';

function makeObservation(overrides: Partial<Observation> = {}): Observation {
  return {
    id: 'obs-1',
    kind: 'file_diff',
    content: 'Modified files:\n  /tmp/file.ts',
    scopeIds: { repoId: '/repo' },
    ts: 1,
    redacted: false,
    ...overrides,
  };
}

function makeSummary(overrides: Partial<Summary> = {}): Summary {
  return {
    id: 'sum-1',
    capsuleId: 'cap-1',
    content: 'Refactored the retrieval tiers.',
    confidence: 0.8,
    createdAt: 1,
    evidenceRefs: [],
    ...overrides,
  };
}

function makePin(target: Observation | Summary, reason?: string): PinResult {
  return {
    pin: {
      id: `pin-${target.id}`,
      targetType: 'kind' in target ? 'observation' : 'summary',
      targetId: target.id,
      ...(reason !== undefined ? { reason } : {}),
      createdAt: 1,
      scopeIds: { repoId: '/repo' },
    },
    target,
  };
}

function makeResult(overrides: Partial<RetrieveResult> = {}): RetrieveResult {
  const candidates: CandidateResult[] = overrides.candidates ?? [];
  return {
    pins: [],
    candidates,
    provenance: {
      query: 'tiers',
      scopeIds: { repoId: '/repo' },
      totalCandidates: candidates.length,
      returnedCandidates: candidates.length,
      truncatedDueToTokenBudget: false,
      providerUsed: 'local-fts',
    },
    ...overrides,
  };
}

describe('formatSearchResult', () => {
  it('shows the current summary when it is the only tier with content', () => {
    const output = formatSearchResult(
      makeResult({ currentSummary: makeSummary({ confidence: 0.8 }) }),
    );

    expect(output).toContain('Current summary:');
    expect(output).toContain('[sum-1] (confidence 0.80)');
    expect(output).toContain('Refactored the retrieval tiers.');
    expect(output).not.toContain('No results found.');
  });

  it('shows pins with their type and a note only when a reason is set', () => {
    const output = formatSearchResult(
      makeResult({
        pins: [
          makePin(makeObservation({ id: 'obs-pinned', content: 'pinned diff' }), 'keep this'),
          makePin(makeSummary({ id: 'sum-pinned', content: 'pinned summary' })),
        ],
      }),
    );

    expect(output).toContain('Pins (2):');
    expect(output).toContain('[PIN] obs-pinned (file_diff)\npinned diff\nNote: keep this\n');
    expect(output).toContain('[PIN] sum-pinned (summary)\npinned summary\n');
    expect(output.match(/Note:/g)).toHaveLength(1);
    expect(output).not.toContain('No results found.');
  });

  it('omits the note for a pin whose reason is an empty string', () => {
    const output = formatSearchResult(
      makeResult({ pins: [makePin(makeObservation({ id: 'obs-pinned' }), '')] }),
    );

    expect(output).toContain('[PIN] obs-pinned (file_diff)');
    expect(output).not.toContain('Note:');
  });

  const headings = ['Pins (', 'Current summary:', 'Candidates:'];

  it('reports no results when every tier is empty and the summary is absent', () => {
    const output = formatSearchResult(makeResult());

    expect(output.endsWith('No results found.')).toBe(true);
    for (const heading of headings) {
      expect(output).not.toContain(heading);
    }
  });

  it('reports no results when every tier is empty and the summary is null', () => {
    // The daemon omits the field, but a null still reaches us from mocks and
    // older clients.
    const result = { ...makeResult(), currentSummary: null } as unknown as RetrieveResult;
    const output = formatSearchResult(result);

    expect(output.endsWith('No results found.')).toBe(true);
    for (const heading of headings) {
      expect(output).not.toContain(heading);
    }
  });

  it('orders the tiers pins, current summary, candidates and labels the count', () => {
    const output = formatSearchResult(
      makeResult({
        pins: [makePin(makeObservation({ id: 'obs-pinned' }))],
        currentSummary: makeSummary(),
        candidates: [
          { entity: makeObservation({ id: 'obs-a', content: 'first hit' }), score: 0.876 },
          { entity: makeSummary({ id: 'sum-b', content: 'second hit' }), score: 0.4 },
        ],
      }),
    );

    expect(output).toContain('Found: 2 candidates (showing 2)\n');
    const pins = output.indexOf('Pins (1):');
    const summary = output.indexOf('Current summary:');
    const candidates = output.indexOf('Candidates:');
    expect(pins).toBeGreaterThan(-1);
    expect(summary).toBeGreaterThan(pins);
    expect(candidates).toBeGreaterThan(summary);
    // Candidate entries keep the pre-#363 format: `[id] (NN%)`, preview, blank.
    expect(output).toContain(
      'Candidates:\n[obs-a] (88%)\nfirst hit\n\n[sum-b] (40%)\nsecond hit\n',
    );
    expect(output).not.toContain('No results found.');
  });

  it('shows candidates without "No results found." when they are the only tier', () => {
    const output = formatSearchResult(
      makeResult({
        candidates: [
          { entity: makeObservation({ id: 'obs-only', content: 'only hit' }), score: 0.5 },
        ],
      }),
    );

    expect(output).toContain('Found: 1 candidates (showing 1)\n');
    expect(output).toContain('Candidates:\n[obs-only] (50%)\nonly hit\n');
    expect(output).not.toContain('Pins (');
    expect(output).not.toContain('Current summary:');
    expect(output).not.toContain('No results found.');
  });

  it('truncates content over 200 characters in every tier', () => {
    const long = (ch: string) => ch.repeat(250);
    const output = formatSearchResult(
      makeResult({
        pins: [makePin(makeObservation({ id: 'obs-pinned', content: long('p') }))],
        currentSummary: makeSummary({ content: long('s') }),
        candidates: [{ entity: makeObservation({ id: 'obs-a', content: long('c') }), score: 1 }],
      }),
    );

    for (const ch of ['p', 's', 'c']) {
      expect(output).toContain(`\n${ch.repeat(200)}...\n`);
      expect(output).not.toContain(ch.repeat(201));
    }
  });

  it('leaves content of exactly 200 characters untruncated', () => {
    const exact = 'x'.repeat(200);
    const output = formatSearchResult(
      makeResult({ currentSummary: makeSummary({ content: exact }) }),
    );

    expect(output).toContain(`\n${exact}\n`);
    expect(output).not.toContain(`${exact}...`);
  });
});
