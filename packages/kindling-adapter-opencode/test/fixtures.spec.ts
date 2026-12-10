/**
 * Behaviour tests for the source fixtures published to adapter authors.
 *
 * Each case feeds the canonical OpenCode event through mapEvent and checks the
 * exact ObservationInput a consumer should produce.
 */

import { describe, expect, it } from 'vitest';

import type { OpenCodeEvent } from '../src/opencode/events.js';
import { mapEvent } from '../src/opencode/mapping.js';
import cases from './fixtures/hook-payload-cases.json';

interface ExpectedObservation {
  kind: string;
  content: string;
  provenance?: Record<string, unknown>;
  scopeIds: Record<string, unknown>;
}

interface FixtureCase {
  name: string;
  eventType: OpenCodeEvent['type'];
  event: OpenCodeEvent;
  expected: ExpectedObservation;
}

const fixtureCases = cases as FixtureCase[];

describe('OpenCode hook-payload fixtures', () => {
  it('covers every observation-producing event type', () => {
    expect(new Set(fixtureCases.map((c) => c.eventType))).toEqual(
      new Set(['tool_call', 'command', 'file_change', 'error', 'message']),
    );
  });

  it.each(fixtureCases.map((c) => [c.name, c] as const))(
    'case %s maps to the published observation',
    (_name, c) => {
      const result = mapEvent(c.event);

      expect(result.error).toBeUndefined();
      expect(result.skip).toBeUndefined();
      expect(result.observation).toEqual(c.expected);
    },
  );

  it.each(fixtureCases.map((c) => [c.name, c] as const))(
    'case %s survives a JSON round-trip unchanged',
    (_name, c) => {
      expect(JSON.parse(JSON.stringify(c))).toEqual(c);
    },
  );
});
