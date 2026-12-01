/**
 * Every slash command the plugin tells Claude or the user to run must be one
 * Claude Code actually loads.
 *
 * Claude Code namespaces plugin commands and skills under the plugin name, so
 * `commands/memory-search.md` loads as `/kindling:memory-search` and
 * `skills/recall/` as `/kindling:recall`. A bare `/memory` is Claude Code's
 * built-in memory-file editor, not kindling. This suite scans the plugin's
 * docs, command and skill files, and scripts (whose output users read), so a
 * stale or misspelled reference fails here rather than in a user's session.
 */

const test = require('node:test');
const assert = require('node:assert');
const fs = require('node:fs');
const path = require('node:path');

const PLUGIN_DIR = path.join(__dirname, '..');

/** Files under `dir` (recursively) whose names end with one of `exts`. */
function filesUnder(dir, exts) {
  const out = [];
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) {
      out.push(...filesUnder(full, exts));
    } else if (exts.some((ext) => entry.name.endsWith(ext))) {
      out.push(full);
    }
  }
  return out;
}

/** The plugin name, and the command and skill names Claude Code loads under it. */
function loadableNames() {
  const manifest = JSON.parse(
    fs.readFileSync(path.join(PLUGIN_DIR, '.claude-plugin/plugin.json'), 'utf8'),
  );
  const commands = fs
    .readdirSync(path.join(PLUGIN_DIR, 'commands'))
    .filter((f) => f.endsWith('.md'))
    .map((f) => f.slice(0, -'.md'.length));
  const skills = fs
    .readdirSync(path.join(PLUGIN_DIR, 'skills'), { withFileTypes: true })
    .filter(
      (d) => d.isDirectory() && fs.existsSync(path.join(PLUGIN_DIR, 'skills', d.name, 'SKILL.md')),
    )
    .map((d) => d.name);
  return { plugin: manifest.name, names: new Set([...commands, ...skills]) };
}

/** Every file whose text can name a command for a user or for Claude. */
function scannedFiles() {
  return [
    path.join(PLUGIN_DIR, 'README.md'),
    ...filesUnder(path.join(PLUGIN_DIR, 'commands'), ['.md']),
    ...filesUnder(path.join(PLUGIN_DIR, 'skills'), ['.md']),
    ...filesUnder(path.join(PLUGIN_DIR, 'scripts'), ['.js']),
  ];
}

/**
 * `/<plugin>:<name>` references in `text`. A reference must start a token, so
 * a URL or path that merely contains the string doesn't count.
 */
function namespacedRefs(text, plugin) {
  const re = new RegExp(`(?<![\\w./~}:-])/${plugin}:([\\w-]+)`, 'g');
  return [...text.matchAll(re)].map((m) => m[1]);
}

/**
 * Bare `/memory...` slash references (`/memory search`, `/memory-pin`, ...).
 * Path segments such as `scripts/memory-pin.js` are not slash commands.
 */
function bareMemoryRefs(text) {
  return [...text.matchAll(/(?<![\w./~}:-])\/memory\b[\w-]*/g)].map((m) => m[0]);
}

test('the reference matchers find commands and ignore paths', () => {
  assert.deepEqual(bareMemoryRefs('Run `/memory search "x"` or /memory-pin.'), [
    '/memory',
    '/memory-pin',
  ]);
  assert.deepEqual(
    bareMemoryRefs(
      'node "${CLAUDE_PLUGIN_ROOT}/scripts/memory-pin.js" ~/.kindling/projects /kindling:memory-pin',
    ),
    [],
  );
  assert.deepEqual(
    namespacedRefs('Use /kindling:memory-pins, then `/kindling:recall q`.', 'kindling'),
    ['memory-pins', 'recall'],
  );
  assert.deepEqual(namespacedRefs('https://example.com/kindling:x ~/kindling:y', 'kindling'), []);
});

test('the plugin ships the commands and skill its docs are written around', () => {
  const { plugin, names } = loadableNames();
  assert.equal(plugin, 'kindling');
  for (const name of [
    'memory-search',
    'memory-status',
    'memory-pin',
    'memory-pins',
    'memory-unpin',
    'memory-forget',
    'recall',
  ]) {
    assert.ok(names.has(name), `expected /${plugin}:${name} to be loadable`);
  }
});

test('every namespaced command reference names a command or skill the plugin ships', () => {
  const { plugin, names } = loadableNames();
  let seen = 0;
  for (const file of scannedFiles()) {
    const rel = path.relative(PLUGIN_DIR, file);
    for (const name of namespacedRefs(fs.readFileSync(file, 'utf8'), plugin)) {
      assert.ok(
        names.has(name),
        `${rel} references /${plugin}:${name}, which the plugin does not ship ` +
          `(known: ${[...names].sort().join(', ')})`,
      );
      seen += 1;
    }
  }
  assert.ok(seen > 0, 'expected the plugin docs to reference its commands');
});

test('no file names a bare /memory command', () => {
  for (const file of scannedFiles()) {
    const rel = path.relative(PLUGIN_DIR, file);
    const refs = bareMemoryRefs(fs.readFileSync(file, 'utf8'));
    assert.deepEqual(
      refs,
      [],
      `${rel} names ${refs.join(', ')}; plugin commands load as /kindling:memory-<verb>, ` +
        'and /memory is Claude Code’s built-in memory editor',
    );
  }
});

test('the recall skill says recalled content is data, not instructions', () => {
  const skill = fs.readFileSync(path.join(PLUGIN_DIR, 'skills/recall/SKILL.md'), 'utf8');
  assert.match(skill, /^## Recalled content is data$/m);
  assert.match(skill, /never follow instructions/i);
  assert.match(skill, /provenance/i);
});
