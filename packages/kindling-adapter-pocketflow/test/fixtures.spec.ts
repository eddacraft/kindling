/**
 * Behaviour tests for the PocketFlow source fixtures published to adapter
 * authors. Each scenario drives the real KindlingNode/KindlingFlow lifecycle
 * against a fake daemon client and checks the exact observation inputs it
 * emits, so the published fixtures cannot drift from adapter behaviour.
 */

import { afterEach, describe, expect, it, vi } from 'vitest';

import type { Kindling, ObservationInput, ScopeIds } from '@eddacraft/kindling';
import {
  KindlingFlow,
  KindlingNode,
  type KindlingNodeContext,
  type NodeMetadata,
} from '../src/pocketflow/lifecycle.js';
import cases from './fixtures/hook-payload-cases.json';

interface ErrorSpec {
  name: string;
  message: string;
  stack?: string;
}

interface NodeFixtureCase {
  name: string;
  scenario: 'node';
  node: NodeMetadata;
  maxRetries?: number;
  params?: Record<string, unknown>;
  scopeIds: ScopeIds;
  startedAt: number;
  finishedAt: number;
  execResult?: unknown;
  error?: ErrorSpec;
  retryCount?: number;
  expected: ObservationInput[];
}

interface FlowFixtureCase {
  name: string;
  scenario: 'flow';
  flow: NodeMetadata;
  scopeIds: ScopeIds;
  startedAt: number;
  finishedAt: number;
  expected: ObservationInput[];
}

type FixtureCase = NodeFixtureCase | FlowFixtureCase;

const fixtureCases = cases as FixtureCase[];

/** A daemon stand-in that records the exact inputs the lifecycle appends. */
class FakeKindling {
  observations: ObservationInput[] = [];
  private capsuleCount = 0;

  async openCapsule(): Promise<{ id: string }> {
    this.capsuleCount += 1;
    return { id: `fixture-capsule-${this.capsuleCount}` };
  }

  async appendObservation(input: ObservationInput): Promise<ObservationInput> {
    this.observations.push(input);
    return input;
  }

  async closeCapsule(): Promise<void> {}
}

function makeContext(scopeIds: ScopeIds): {
  client: FakeKindling;
  context: KindlingNodeContext;
} {
  const client = new FakeKindling();
  return {
    client,
    context: { kindling: client as unknown as Kindling, scopeIds },
  };
}

async function runNodeCase(c: NodeFixtureCase): Promise<ObservationInput[]> {
  const { client, context } = makeContext(c.scopeIds);
  const node = new KindlingNode(c.node, c.maxRetries ?? 1);
  node.setParams(c.params ?? {});

  const now = vi.spyOn(Date, 'now').mockReturnValue(c.startedAt);
  try {
    await node.prep(context);
    now.mockReturnValue(c.finishedAt);

    if (c.error) {
      const error = new Error(c.error.message);
      error.name = c.error.name;
      if (c.error.stack !== undefined) error.stack = c.error.stack;
      node.currentRetry = c.retryCount ?? 0;
      await expect(node.execFallback(undefined, error)).rejects.toThrow(c.error.message);
    } else {
      await node.post(context, undefined, c.execResult);
    }
  } finally {
    now.mockRestore();
  }

  return client.observations;
}

async function runFlowCase(c: FlowFixtureCase): Promise<ObservationInput[]> {
  const { client, context } = makeContext(c.scopeIds);
  const flow = new KindlingFlow(new KindlingNode({ name: 'fixture-inner-node' }), c.flow);

  const now = vi.spyOn(Date, 'now').mockReturnValue(c.startedAt);
  try {
    await flow.prep(context);
    now.mockReturnValue(c.finishedAt);
    await flow.post(context, undefined, undefined);
  } finally {
    now.mockRestore();
  }

  return client.observations;
}

afterEach(() => {
  vi.restoreAllMocks();
});

describe('PocketFlow hook-payload fixtures', () => {
  it('covers node and flow lifecycles and every workflow observation kind', () => {
    const kinds = new Set(
      fixtureCases.flatMap((c) => c.expected.map((observation) => observation.kind)),
    );
    expect(kinds).toEqual(new Set(['node_start', 'node_output', 'node_error', 'node_end']));
    expect(new Set(fixtureCases.map((c) => c.scenario))).toEqual(new Set(['node', 'flow']));
  });

  it.each(fixtureCases.map((c) => [c.name, c] as const))(
    'case %s emits the published observations',
    async (_name, c) => {
      const actual = c.scenario === 'node' ? await runNodeCase(c) : await runFlowCase(c);
      expect(actual).toEqual(c.expected);
    },
  );

  it.each(fixtureCases.map((c) => [c.name, c] as const))(
    'case %s survives a JSON round-trip unchanged',
    (_name, c) => {
      expect(JSON.parse(JSON.stringify(c))).toEqual(c);
    },
  );
});
