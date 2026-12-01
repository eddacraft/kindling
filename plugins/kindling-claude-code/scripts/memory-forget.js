#!/usr/bin/env node
const { dbPath, runJson } = require('./lib/kindling.js');
const {
  forgetListPageSize,
  resolveObservationIdFromPages,
} = require('./lib/resolve-observation-id.js');

const cwd = process.cwd();
const db = dbPath(cwd);
const obsId = process.argv[2] || '';

if (!obsId) {
  console.log('Usage: /kindling:memory-forget <observation-id>');
  console.log('Find observation IDs using /kindling:memory-search');
  process.exit(0);
}

// Prefix-resolve the observation id. `kindling forget` takes an exact id, so we
// scan `list observations --json` (raw rows: { id, kind, content, ... }) across
// every page — not just the first 500 — and honour an exact id as soon as it
// appears rather than treating it as a prefix of the truncated window.
const result = resolveObservationIdFromPages(
  (limit) => runJson(['list', 'observations', '--db', db, '--limit', String(limit), '--json']),
  obsId,
  forgetListPageSize(),
);

if (result.kind === 'missing') {
  console.log('Observation not found: ' + obsId);
  process.exit(0);
}

// Refuse to act on an ambiguous prefix: redacting is destructive, so when more
// than one observation matches we abort and show full IDs to disambiguate
// rather than silently picking the first row.
if (result.kind === 'ambiguous') {
  console.log('Ambiguous observation id: ' + obsId);
  console.log('Multiple observations match this prefix. Re-run with a longer id:');
  for (const m of result.matches) {
    console.log('  ' + String(m.id));
  }
  process.exit(0);
}

const obs = result.observation;

runJson(['forget', obs.id, '--db', db, '--json']);

const preview = (obs.content || '').substring(0, 100).replace(/\n/g, ' ');
console.log('Redacted observation:');
console.log('  ID: ' + String(obs.id).substring(0, 8));
console.log('  Kind: ' + obs.kind);
console.log('  Content: ' + preview + '...');
console.log('');
console.log('This observation has been removed from search results.');
