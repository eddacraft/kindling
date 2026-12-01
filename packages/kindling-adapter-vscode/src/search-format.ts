/**
 * Text rendering for the **Kindling: Search Memory** command.
 *
 * Kept free of `vscode` imports so it can be unit-tested without an editor
 * host.
 */

import type { RetrieveResult } from '@eddacraft/kindling';

const PREVIEW_LENGTH = 200;

/**
 * Render a retrieval result for the output channel. Tiers appear in contract
 * order; "No results found." is printed only when every tier is empty.
 */
export function formatSearchResult(result: RetrieveResult): string {
  const lines: string[] = [
    `Query: "${result.provenance.query}"`,
    `Found: ${result.provenance.totalCandidates} candidates (showing ${result.provenance.returnedCandidates})`,
    '',
  ];

  if (result.pins.length > 0) {
    lines.push(`Pins (${result.pins.length}):`);
    for (const { pin, target } of result.pins) {
      lines.push(`[PIN] ${target.id} (${'kind' in target ? target.kind : 'summary'})`);
      lines.push(preview(target.content));
      if (typeof pin.reason === 'string' && pin.reason.length > 0) {
        lines.push(`Note: ${pin.reason}`);
      }
      lines.push('');
    }
  }

  // The daemon omits `currentSummary` when absent, but older clients and
  // mocks send `null`; treat both as absent.
  const summary = result.currentSummary ?? undefined;
  if (summary) {
    lines.push('Current summary:');
    lines.push(`[${summary.id}] (confidence ${summary.confidence.toFixed(2)})`);
    lines.push(preview(summary.content));
    lines.push('');
  }

  if (result.candidates.length > 0) {
    lines.push('Candidates:');
  }
  for (const candidate of result.candidates) {
    lines.push(`[${candidate.entity.id}] (${(candidate.score * 100).toFixed(0)}%)`);
    lines.push(preview(candidate.entity.content));
    lines.push('');
  }

  if (result.pins.length === 0 && !summary && result.candidates.length === 0) {
    lines.push('No results found.');
  }

  return lines.join('\n');
}

function preview(text: string): string {
  return text.length > PREVIEW_LENGTH ? `${text.slice(0, PREVIEW_LENGTH)}...` : text;
}
