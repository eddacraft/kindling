#!/usr/bin/env node
/**
 * Synthetic fixture tests for scripts/release.mjs (Node ESM port).
 *
 * These tests create temporary git worktrees and JSON evidence only. They do
 * not run product builds, installs, network fetches, publication, or security
 * tests, and they never invoke a Python runtime.
 *
 * Run with: node --test scripts/test_release.mjs
 */

import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { test } from 'node:test';

import {
  actualPluginVersions,
  gitEnvironment,
  isJsonObject,
  MAX_FUTURE_SKEW_MICROS,
  parseArgs,
  parseJson,
  parseTimestamp,
  pythonRepr,
  RecordCheck,
  runGit as runGitMetadata,
  stringifyJson,
} from './release.mjs';

const SCRIPT = path.join(path.dirname(fileURLToPath(import.meta.url)), 'release.mjs');
const PUBLISH_SCRIPT = path.join(
  path.dirname(fileURLToPath(import.meta.url)),
  'publish.sh',
);
const EXPECTED_PUBLISH_CRATES = [
  'kindling-types',
  'kindling-store',
  'kindling-provider',
  'kindling-service',
  'kindling-server',
  'kindling-client',
  'kindling-runtime',
  'eddacraft-kindling',
];
export const TARGETS = [
  'x86_64-unknown-linux-gnu',
  'aarch64-unknown-linux-gnu',
  'x86_64-unknown-linux-musl',
  'aarch64-unknown-linux-musl',
  'x86_64-apple-darwin',
  'aarch64-apple-darwin',
  'x86_64-pc-windows-gnu',
];
export const CRATES = [
  'kindling-types',
  'kindling-store',
  'kindling-provider',
  'kindling-service',
  'kindling-server',
  'kindling-client',
  'kindling-runtime',
  'eddacraft-kindling',
];
export const DOC_CHECKS = [
  'release_docs',
  'upgrade_notes',
  'daemon_restart',
  'bundle_compatibility',
  'macos_durability_caveat',
  'hosted_cli_reference',
  'hosted_install_guide',
  'readme_install',
];
export const SECURITY_ADVISORIES = [
  'GHSA-jx2j-p2x6-3fwr',
  'GHSA-r2h2-m43q-j62x',
  'GHSA-cm97-gg6r-7v24',
  'GHSA-5qfw-p5w5-5j9c',
];
export const SECURITY_REVIEW_TOPICS = [
  'url_redaction',
  'shell_assignment_redaction',
  'capture_truncation',
  'windows_path_acl',
  'credential_cleanup_ownership',
  'default_backlog_upgrade_transitions',
];
export const LOCAL_CHECKS = [
  'cargo_fmt',
  'cargo_clippy',
  'cargo_build',
  'cargo_test',
  'schema_sync',
  'pnpm_build',
  'pnpm_type_check',
  'pnpm_lint',
  'pnpm_test',
  'vsix_package',
  'release_docs',
];

// ---------------------------------------------------------------------------
// Legacy scenario mapping and accounting.
//
// Source: scripts/test_release.py at d9922c95 (removed by this change).
// The Python file has 46 unittest methods. Forty-five invoke the CLI, making
// 110 preflight invocations when loop/subTest iterations are counted; the
// remaining method is the git-environment unit test.
//
// Those 110 invocations split into 96 core scenario units plus 14 strict
// JSON/lexical units:
//   - 96 core units: all evidence, freshness, binding, hold/disposition,
//     CLI-output and no-shell-execution cases;
//   - 14 strict/lexical units: invalid JSON (1), candidate/evidence
//     duplicate keys (3), package/plugin manifest duplicate keys (2), and
//     schema_version integer lexical contract (8).
//
// Each Python method maps to a `fixtureTest` with the same normalized name;
// each loop/subTest case maps to a `subFixtureTest`. This port also adds
// explicit 1e0, escaped-key, finite/boolean, UTF-8, timestamp and CLI
// regression cases. The source remains available with
// `git show HEAD^:scripts/test_release.py` for parity review.
// ---------------------------------------------------------------------------

function cleanGitEnvironment() {
  const env = { ...process.env };
  delete env.GIT_DIR;
  delete env.GIT_WORK_TREE;
  return env;
}

function runGit(root, ...args) {
  const result = spawnSync('git', args, {
    cwd: root,
    env: cleanGitEnvironment(),
    encoding: 'utf8',
    shell: false,
  });
  if (result.status !== 0) {
    throw new Error(`git ${args.join(' ')} failed: ${result.stderr}`);
  }
  return (result.stdout ?? '').trim();
}

function clone(value) {
  return structuredClone(value);
}

export class ReleaseFixture {
  constructor() {
    this.tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'kindling-release-node-'));
    this.root = path.join(this.tmp, 'repo');
    fs.mkdirSync(this.root);
    this.candidatePath = path.join(this.tmp, 'candidate.json');
    this.evidencePath = path.join(this.tmp, 'evidence.json');
    this.now = Date.now();
    this.writeRepo();
    runGit(this.root, 'init', '-q');
    runGit(this.root, 'add', '.');
    runGit(
      this.root,
      '-c',
      'user.name=Kindling Fixture',
      '-c',
      'user.email=fixture@example.invalid',
      '-c',
      'commit.gpgsign=false',
      'commit',
      '-q',
      '-m',
      'fixture candidate',
    );
    this.sha = runGit(this.root, 'rev-parse', 'HEAD');
    this.candidate = {
      schema_version: 1,
      candidate_sha: this.sha,
      version: '0.5.0',
    };
    this.evidence = this.validEvidence();
  }

  cleanup() {
    fs.rmSync(this.tmp, { recursive: true, force: true, maxRetries: 3 });
  }

  write(relative, text) {
    const filePath = path.join(this.root, relative);
    fs.mkdirSync(path.dirname(filePath), { recursive: true });
    fs.writeFileSync(filePath, text, 'utf8');
  }

  writeRepo() {
    this.write('Cargo.toml', '[workspace]\n\n[workspace.package]\nversion = "0.5.0"\n');
    this.write('package.json', `${JSON.stringify({ version: '0.5.0' })}\n`);
    this.write(
      'packages/kindling/package.json',
      `${JSON.stringify({ name: '@eddacraft/kindling', version: '0.5.0' })}\n`,
    );
    this.write(
      'packages/kindling-adapter-vscode/package.json',
      `${JSON.stringify({
        name: '@eddacraft/kindling-adapter-vscode',
        version: '0.5.0',
      })}\n`,
    );
    this.write(
      '.claude-plugin/marketplace.json',
      `${JSON.stringify(
        {
          metadata: { version: '0.1.4' },
          plugins: [{ name: 'kindling', version: '0.1.4' }],
        },
        null,
        0,
      )}\n`,
    );
    this.write(
      'plugins/kindling-claude-code/.claude-plugin/plugin.json',
      `${JSON.stringify({ name: 'kindling', version: '0.1.4' })}\n`,
    );
  }

  timestamp(deltaMs) {
    return new Date(this.now + deltaMs).toISOString();
  }

  runRecord(runId = 4100, headSha = null) {
    const head = headSha ?? this.sha;
    return {
      repository: 'eddacraft/kindling',
      event: 'workflow_dispatch',
      run_id: runId,
      run_url: `https://github.com/eddacraft/kindling/actions/runs/${runId}`,
      head_sha: head,
      conclusion: 'success',
      observed_at: this.timestamp(-2 * 60 * 60 * 1000),
    };
  }

  securityDispositions() {
    const dispositions = {};
    const keys = [...SECURITY_ADVISORIES, ...SECURITY_REVIEW_TOPICS];
    for (const [index, key] of keys.entries()) {
      dispositions[key] = {
        disposition: ['accepted', 'remediated', 'not-applicable'][index % 3],
        decided_by: 'Synthetic Security Reviewer',
        rationale: 'Synthetic fixture rationale; not real security evidence.',
        reference: `https://example.invalid/protected-ledger/${key}`,
      };
    }
    return dispositions;
  }

  validEvidence() {
    const sha = this.sha;
    const version = '0.5.0';
    const fresh = this.timestamp(-2 * 60 * 60 * 1000);
    const build = this.runRecord(4101);
    Object.assign(build, {
      candidate_sha: sha,
      version,
      workflow: '.github/workflows/release.yml',
      artifacts_only: true,
      targets: Object.fromEntries(TARGETS.map((target) => [target, 'success'])),
    });
    const apfs = this.runRecord(4102, 'a'.repeat(40));
    delete apfs.head_sha;
    Object.assign(apfs, {
      candidate_sha: sha,
      version,
      workflow: '.github/workflows/apfs-benchmark.yml',
      workflow_sha: 'a'.repeat(40),
      workflow_ref: 'refs/heads/main',
      candidate_checkout_clean: true,
      report_valid: true,
      filesystem: 'apfs',
      durability_measured: true,
      run_count: 5,
      outcome: 'not-applicable',
      power_loss_proof: false,
    });
    const failpoints = this.runRecord(4103);
    Object.assign(failpoints, {
      candidate_sha: sha,
      version,
      workflow: '.github/workflows/failpoints.yml',
      jobs: {
        ubuntu: { conclusion: 'success', skipped: false },
        macos: { conclusion: 'success', skipped: false },
        'windows-tcp': { conclusion: 'success', skipped: false },
      },
    });
    return {
      schema_version: 1,
      candidate_sha: sha,
      version,
      records: {
        candidate_build: build,
        ext4_gate: {
          candidate_sha: sha,
          version,
          recorded_at: fresh,
          evidence_ref: 'ENGINEERING-HISTORY.md#050-ext4-gate',
          command:
            'cargo run -p kindling-bench --release -- --profile ' +
            'standard --only-group keyed-durable --runs 5 ' +
            '--data-dir /mnt/ext4/kindling',
          filesystem: 'ext4',
          durability_measured: true,
          outcome: 'pass',
          runs: 5,
          median_p95_us: {
            'ordinary-append-mixed': 468.8,
            'keyed-append-replay': 229.2,
          },
        },
        local_checks: {
          candidate_sha: sha,
          version,
          recorded_at: fresh,
          evidence_ref: 'scratch/local-checks.log',
          checks: Object.fromEntries(LOCAL_CHECKS.map((name) => [name, 'pass'])),
        },
        apfs_report: apfs,
        packaged_crates_roundtrip: {
          candidate_sha: sha,
          version,
          recorded_at: fresh,
          evidence_ref: 'scratch/package-roundtrip.log',
          roundtrip_ref: 'scratch/package-roundtrip-commit-restart-lookup.log',
          outcome: 'pass',
          crate_source: 'packaged',
          crates: [...CRATES],
          checks: {
            package: 'pass',
            commit: 'pass',
            restart: 'pass',
            lookup: 'pass',
          },
        },
        publish_preflight: {
          candidate_sha: sha,
          version,
          recorded_at: fresh,
          evidence_ref: 'scratch/publish-preflight.log',
          command: 'DRY_RUN=1 scripts/publish.sh',
          outcome: 'pass',
          crates: Object.fromEntries(CRATES.map((crate) => [crate, { outcome: 'pass' }])),
        },
        failpoint_matrix: failpoints,
        plugin_upgrade: {
          candidate_sha: sha,
          version,
          recorded_at: fresh,
          evidence_ref: 'scratch/plugin-upgrade.log',
          binary_version: version,
          plugin_version: '0.1.4',
          marketplace_version: '0.1.4',
          checks: {
            plugin_upgrade: 'pass',
            session_end: 'pass',
            compaction_or_resume: 'pass',
          },
        },
        docs_qualification: {
          candidate_sha: sha,
          version,
          observed_at: fresh,
          checked_by: 'Release Maintainer',
          evidence_ref: 'scratch/docs-qualification.md',
          checks: Object.fromEntries(DOC_CHECKS.map((name) => [name, 'pass'])),
        },
        security_acceptance: {
          candidate_sha: sha,
          version,
          accepted_at: fresh,
          accepted_by: 'Synthetic Security Reviewer',
          reference:
            'https://example.invalid/protected-ledger/security-acceptance',
          decision: 'accepted',
          dispositions: this.securityDispositions(),
        },
        josh_authorization: {
          candidate_sha: sha,
          version,
          authorized_at: fresh,
          authorized_by: 'Josh',
          decision: 'authorized',
          reference: 'https://example.invalid/protected-ledger/josh-authorization',
        },
      },
    };
  }

  writeInputs(candidate = true, evidence = true) {
    if (candidate) {
      fs.writeFileSync(this.candidatePath, JSON.stringify(this.candidate), 'utf8');
    }
    if (evidence) {
      fs.writeFileSync(this.evidencePath, JSON.stringify(this.evidence), 'utf8');
    }
  }

  runPreflight(extra = [], { candidate = true, evidence = true, jsonOutput = true } = {}) {
    this.writeInputs(candidate, evidence);
    const command = [
      SCRIPT,
      '--repo-root',
      this.root,
      '--candidate',
      this.candidatePath,
      '--evidence',
      this.evidencePath,
    ];
    if (jsonOutput) command.push('--json');
    command.push(...extra);
    return spawnSync(process.execPath, command, {
      encoding: 'utf8',
      env: cleanGitEnvironment(),
      shell: false,
    });
  }

  assertFails(result, ...needles) {
    assert.equal(
      result.status,
      1,
      `expected exit 1, got ${result.status}\nstdout: ${result.stdout}\nstderr: ${result.stderr}`,
    );
    const payload = JSON.parse(result.stdout);
    assert.equal(payload.status, 'not_qualified', JSON.stringify(payload));
    const combined = payload.errors.join('\n');
    for (const needle of needles) {
      assert.ok(
        combined.includes(needle),
        `${JSON.stringify(needle)} not in ${JSON.stringify(combined)}`,
      );
    }
    return payload;
  }
}

function fixtureTest(name, fn) {
  test(name, async (t) => {
    const fixture = new ReleaseFixture();
    t.after(() => fixture.cleanup());
    await fn(fixture, t);
  });
}

function subFixtureTest(t, name, fn) {
  return t.test(name, async (subtest) => {
    const fixture = new ReleaseFixture();
    subtest.after(() => fixture.cleanup());
    await fn(fixture, subtest);
  });
}

function assertQualified(result) {
  assert.equal(
    result.status,
    0,
    `expected exit 0, got ${result.status}\nstdout: ${result.stdout}\nstderr: ${result.stderr}`,
  );
  const payload = JSON.parse(result.stdout);
  assert.equal(payload.status, 'qualified', JSON.stringify(payload));
  return payload;
}

// ---------------------------------------------------------------------------
// Port of the legacy Python scenario groups (46 test methods).
// ---------------------------------------------------------------------------

fixtureTest('help succeeds without candidate or evidence', () => {
  const result = spawnSync(process.execPath, [SCRIPT, '--help'], {
    encoding: 'utf8',
    shell: false,
  });
  assert.equal(result.status, 0, result.stderr);
  assert.match(result.stdout, /Read-only Kindling release evidence preflight/);
  assert.match(result.stdout, /never builds/);
  assert.match(result.stdout, /manual\/unimplemented/);
});

fixtureTest('absent candidate fails actionably', (fixture) => {
  const result = fixture.runPreflight([], { candidate: false, evidence: false });
  assert.equal(result.status, 1);
  const payload = JSON.parse(result.stdout);
  assert.equal(payload.status, 'error');
  assert.match(payload.error, /candidate file not found/);
  assert.match(payload.error, /40-character lowercase/);
});

fixtureTest('absent evidence fails actionably', (fixture) => {
  const result = fixture.runPreflight([], { evidence: false });
  assert.equal(result.status, 1);
  const payload = JSON.parse(result.stdout);
  assert.equal(payload.status, 'error');
  assert.match(payload.error, /evidence file not found/);
  assert.match(payload.error, /release-runbook\.md#evidence-preflight-read-only/);
});

fixtureTest('valid evidence qualifies without claiming publication', (fixture) => {
  const payload = assertQualified(fixture.runPreflight());
  assert.equal(payload.evidence_status, 'structurally-valid-unverified');
  assert.equal(payload.verification, 'unverified');
  assert.match(payload.interpretation, /not independently observed truth/);
  assert.deepEqual(payload.stages, {
    built: 'yes',
    qualified: 'yes',
    published: 'manual/unimplemented',
    verified: 'manual/unimplemented',
  });
  assert.ok(payload.checks.every((check) => check.ok));
});

fixtureTest('human output reports qualified', (fixture) => {
  const result = fixture.runPreflight([], { jsonOutput: false });
  assert.equal(result.status, 0, result.stdout + result.stderr);
  assert.match(result.stdout, /EVIDENCE STRUCTURALLY VALID \/ UNVERIFIED/);
  assert.match(result.stdout, /not independently observed truth/);
  assert.match(result.stdout, /QUALIFIED/);
  assert.match(result.stdout, /remain manual/);
});

fixtureTest('abbreviated candidate sha is rejected', (fixture) => {
  fixture.candidate.candidate_sha = fixture.sha.slice(0, 12);
  const result = fixture.runPreflight();
  const payload = fixture.assertFails(result, 'full 40-character lowercase');
  assert.equal(payload.candidate_sha, null);
});

fixtureTest('candidate must be current head', (fixture) => {
  fixture.candidate.candidate_sha = '0'.repeat(40);
  fixture.evidence.candidate_sha = '0'.repeat(40);
  fixture.assertFails(
    fixture.runPreflight(),
    'HEAD is',
    'expected the full candidate SHA',
  );
});

fixtureTest('dirty tracked tree is rejected', (fixture) => {
  fixture.write(
    'Cargo.toml',
    '[workspace]\n\n[workspace.package]\nversion = "0.5.1"\n',
  );
  fixture.assertFails(fixture.runPreflight(), 'tracked working tree is dirty');
});

fixtureTest('candidate version must match every manifest', (fixture) => {
  fixture.candidate.version = '0.5.1';
  fixture.evidence.version = '0.5.1';
  fixture.assertFails(
    fixture.runPreflight(),
    'Cargo.toml workspace version',
    'package.json',
  );
});

fixtureTest('every record is bound to the candidate', (fixture) => {
  fixture.evidence.records.ext4_gate.candidate_sha = 'f'.repeat(40);
  fixture.assertFails(
    fixture.runPreflight(),
    'ext4_gate: candidate_sha must be',
  );
});

fixtureTest('missing required record fails closed', (fixture) => {
  delete fixture.evidence.records.security_acceptance;
  fixture.assertFails(
    fixture.runPreflight(),
    'security_acceptance: required evidence record is missing',
  );
});

fixtureTest('missing optional build record is not recorded', (fixture) => {
  delete fixture.evidence.records.candidate_build;
  const payload = assertQualified(fixture.runPreflight());
  assert.equal(payload.stages.built, 'not-recorded');
});

fixtureTest('invalid optional build record fails closed', (fixture) => {
  fixture.evidence.records.candidate_build.targets[TARGETS[0]] = 'failure';
  const payload = fixture.assertFails(fixture.runPreflight(), "must be 'success'");
  assert.equal(payload.stages.built, 'no');
});

fixtureTest('stale external observation fails', (fixture) => {
  fixture.evidence.records.failpoint_matrix.observed_at = fixture.timestamp(
    -8 * 24 * 60 * 60 * 1000,
  );
  fixture.assertFails(
    fixture.runPreflight(),
    'failpoint_matrix: observed_at is stale',
  );
});

fixtureTest('freshness window is explicit and configurable', (fixture) => {
  fixture.evidence.records.failpoint_matrix.observed_at = fixture.timestamp(
    -8 * 24 * 60 * 60 * 1000,
  );
  assertQualified(fixture.runPreflight(['--max-observation-age-days', '10']));
});

fixtureTest('immutable test evidence has no wall clock expiry', (fixture) => {
  const old = fixture.timestamp(-90 * 24 * 60 * 60 * 1000);
  fixture.evidence.records.ext4_gate.recorded_at = old;
  fixture.evidence.records.packaged_crates_roundtrip.recorded_at = old;
  fixture.evidence.records.plugin_upgrade.recorded_at = old;
  assertQualified(fixture.runPreflight());
});

fixtureTest('future observation fails', (fixture) => {
  fixture.evidence.records.security_acceptance.accepted_at = fixture.timestamp(
    2 * 60 * 60 * 1000,
  );
  fixture.assertFails(
    fixture.runPreflight(),
    'security_acceptance: accepted_at is in the future',
  );
});

fixtureTest('ext4 gate requires ext4 durability and budget', async (fixture, t) => {
  const mutations = [
    ['filesystem', 'apfs', "filesystem must be 'ext4'"],
    ['durability_measured', false, 'durability_measured must be true'],
    ['outcome', 'fail', "outcome must be 'pass'"],
    ['runs', 4, 'runs must be 5'],
  ];
  for (const [key, value, message] of mutations) {
    await subFixtureTest(t, key, (caseFixture) => {
      caseFixture.evidence.records.ext4_gate[key] = value;
      caseFixture.assertFails(caseFixture.runPreflight(), message);
    });
  }
  await subFixtureTest(t, 'median budget', (caseFixture) => {
    caseFixture.evidence.records.ext4_gate.median_p95_us['ordinary-append-mixed'] = 1000;
    caseFixture.assertFails(
      caseFixture.runPreflight(),
      'below 1000 microseconds',
    );
  });
  void fixture;
});

fixtureTest(
  'apfs report is report-only and not power loss proof',
  async (fixture, t) => {
    const mutations = [
      ['outcome', 'pass', "must be 'not-applicable'"],
      ['power_loss_proof', true, 'power_loss_proof must be false'],
      ['run_count', 4, 'run_count must be 5'],
      [
        'candidate_checkout_clean',
        false,
        'candidate_checkout_clean must be true',
      ],
    ];
    for (const [key, value, message] of mutations) {
      await subFixtureTest(t, key, (caseFixture) => {
        caseFixture.evidence.records.apfs_report[key] = value;
        caseFixture.assertFails(caseFixture.runPreflight(), message);
      });
    }
    void fixture;
  },
);

fixtureTest(
  'failpoint matrix requires manual full final commit matrix',
  async (fixture, t) => {
    const cases = [
      [
        'missing windows',
        (evidence) => {
          delete evidence.records.failpoint_matrix.jobs['windows-tcp'];
        },
        "missing job 'windows-tcp'",
      ],
      [
        'skipped macos',
        (evidence) => {
          evidence.records.failpoint_matrix.jobs.macos.skipped = true;
        },
        'skipped=false',
      ],
      [
        'push event',
        (evidence) => {
          evidence.records.failpoint_matrix.event = 'push';
        },
        'workflow_dispatch',
      ],
      [
        'wrong head',
        (evidence) => {
          evidence.records.failpoint_matrix.head_sha = 'b'.repeat(40);
        },
        'is not the candidate',
      ],
    ];
    for (const [name, mutate, message] of cases) {
      await subFixtureTest(t, name, (caseFixture) => {
        const evidence = clone(caseFixture.evidence);
        mutate(evidence);
        caseFixture.evidence = evidence;
        caseFixture.assertFails(caseFixture.runPreflight(), message);
      });
    }
    void fixture;
  },
);

fixtureTest('failpoint matrix accepts actions job names', (fixture) => {
  fixture.evidence.records.failpoint_matrix.jobs = {
    'failpoints (ubuntu-latest)': { conclusion: 'success', skipped: false },
    'failpoints (macos-latest)': { conclusion: 'success', skipped: false },
    'failpoints (windows tcp)': { conclusion: 'success', skipped: false },
  };
  assertQualified(fixture.runPreflight());
});

fixtureTest(
  'packaged roundtrip requires all crates and steps',
  async (fixture, t) => {
    const cases = [
      [
        'missing crate',
        (evidence) => {
          evidence.records.packaged_crates_roundtrip.crates = CRATES.filter(
            (crate) => crate !== 'kindling-runtime',
          );
        },
        'kindling-runtime',
      ],
      [
        'failed lookup',
        (evidence) => {
          evidence.records.packaged_crates_roundtrip.checks.lookup = 'fail';
        },
        "checks.lookup must be 'pass'",
      ],
      [
        'workspace source',
        (evidence) => {
          evidence.records.packaged_crates_roundtrip.crate_source = 'workspace';
        },
        "crate_source must be 'packaged'",
      ],
    ];
    for (const [name, mutate, message] of cases) {
      await subFixtureTest(t, name, (caseFixture) => {
        const evidence = clone(caseFixture.evidence);
        mutate(evidence);
        caseFixture.evidence = evidence;
        caseFixture.assertFails(caseFixture.runPreflight(), message);
      });
    }
    void fixture;
  },
);

fixtureTest('plugin versions and upgrade checks are required', async (fixture, t) => {
  const cases = [
    [
      'plugin version',
      (evidence) => {
        evidence.records.plugin_upgrade.plugin_version = '9.9.9';
      },
      'does not match plugin.json',
    ],
    [
      'session_end skipped',
      (evidence) => {
        evidence.records.plugin_upgrade.checks.session_end = 'skipped';
      },
      "checks.session_end must be 'pass'",
    ],
  ];
  for (const [name, mutate, message] of cases) {
    await subFixtureTest(t, name, (caseFixture) => {
      const evidence = clone(caseFixture.evidence);
      mutate(evidence);
      caseFixture.evidence = evidence;
      caseFixture.assertFails(caseFixture.runPreflight(), message);
    });
  }
  void fixture;
});

fixtureTest('docs qualification requires upgrade and hosted docs', (fixture) => {
  delete fixture.evidence.records.docs_qualification.checks.macos_durability_caveat;
  fixture.assertFails(
    fixture.runPreflight(),
    'checks.macos_durability_caveat',
  );
});

fixtureTest('security acceptance requires a human reference', async (fixture, t) => {
  for (const key of ['accepted_by', 'reference']) {
    await subFixtureTest(t, key, (caseFixture) => {
      const evidence = clone(caseFixture.evidence);
      evidence.records.security_acceptance[key] = '';
      caseFixture.evidence = evidence;
      caseFixture.assertFails(
        caseFixture.runPreflight(),
        `security_acceptance: ${key}`,
      );
    });
  }
  void fixture;
});

fixtureTest('security acceptance rejects placeholder', (fixture) => {
  fixture.evidence.records.security_acceptance.accepted_by = 'CI';
  fixture.assertFails(fixture.runPreflight(), 'not a placeholder');
});

fixtureTest('josh hold blocks release', (fixture) => {
  Object.assign(fixture.evidence.records.josh_authorization, {
    decision: 'hold',
    hold_reason: 'awaiting final security review',
  });
  fixture.assertFails(fixture.runPreflight(), 'release is on Josh hold');
});

fixtureTest('josh authorization cannot be delegated to automation', (fixture) => {
  fixture.evidence.records.josh_authorization.authorized_by = 'release-bot';
  fixture.assertFails(fixture.runPreflight(), 'authorized_by must be Josh');
});

fixtureTest('evidence commands are never executed', (fixture) => {
  const marker = path.join(fixture.tmp, 'executed');
  fixture.evidence.records.ext4_gate.command = `touch ${marker}`;
  fixture.evidence.records.ext4_gate.evidence_ref = `$(touch ${marker})`;
  const result = fixture.runPreflight();
  assert.equal(result.status, 0, result.stdout + result.stderr);
  assert.equal(fs.existsSync(marker), false, 'evidence data was executed as a command');
});

fixtureTest('invalid json fails actionably', (fixture) => {
  fs.writeFileSync(fixture.candidatePath, '{not json', 'utf8');
  const result = fixture.runPreflight([], { candidate: false, evidence: false });
  assert.equal(result.status, 1);
  const payload = JSON.parse(result.stdout);
  assert.equal(payload.status, 'error');
  assert.match(payload.error, /not readable JSON/);
});

fixtureTest(
  'duplicate json keys are rejected for candidate and evidence',
  async (fixture, t) => {
    await subFixtureTest(t, 'candidate', (caseFixture) => {
      fs.writeFileSync(
        caseFixture.candidatePath,
        `{"schema_version": 1, "schema_version": 1, ` +
          `"candidate_sha": "${caseFixture.sha}", "version": "0.5.0"}`,
        'utf8',
      );
      const result = caseFixture.runPreflight([], {
        candidate: false,
        evidence: false,
      });
      assert.equal(result.status, 1);
      const payload = JSON.parse(result.stdout);
      assert.equal(payload.status, 'error');
      assert.match(payload.error, /duplicate JSON key 'schema_version'/);
    });
    for (const [label, mutate] of [
      [
        'top-level',
        (text) =>
          text.replace(
            '"schema_version":1,',
            '"schema_version":1,"schema_version":1,',
          ),
      ],
      [
        'nested',
        (text) =>
          text.replace(
            '"outcome":"pass",',
            '"outcome":"pass","outcome":"pass",',
          ),
      ],
    ]) {
      await subFixtureTest(t, label, (caseFixture) => {
        fs.writeFileSync(
          caseFixture.evidencePath,
          mutate(JSON.stringify(caseFixture.evidence)),
          'utf8',
        );
        const result = caseFixture.runPreflight([], { evidence: false });
        assert.equal(result.status, 1);
        const payload = JSON.parse(result.stdout);
        assert.equal(payload.status, 'error');
        assert.match(payload.error, /duplicate JSON key/);
      });
    }
    void fixture;
  },
);

fixtureTest('duplicate json keys are rejected in manifests', async (fixture, t) => {
  await subFixtureTest(t, 'package.json', (caseFixture) => {
    caseFixture.write('package.json', '{"version": "0.5.0", "version": "0.5.0"}\n');
    caseFixture.assertFails(
      caseFixture.runPreflight(),
      "duplicate JSON key 'version'",
    );
  });
  await subFixtureTest(t, 'marketplace.json', (caseFixture) => {
    caseFixture.write(
      '.claude-plugin/marketplace.json',
      '{"metadata": {"version": "0.1.4", "version": "0.1.4"}, ' +
        '"plugins": [{"name": "kindling", "version": "0.1.4"}]}',
    );
    caseFixture.assertFails(
      caseFixture.runPreflight(),
      "duplicate JSON key 'version'",
    );
  });
  await subFixtureTest(t, 'escaped package key', (caseFixture) => {
    caseFixture.write(
      'package.json',
      '{"version":"0.5.0","\\u0076ersion":"0.5.0"}\n',
    );
    caseFixture.assertFails(
      caseFixture.runPreflight(),
      "duplicate JSON key 'version'",
    );
  });
  await subFixtureTest(t, 'escaped marketplace key', (caseFixture) => {
    caseFixture.write(
      '.claude-plugin/marketplace.json',
      '{"metadata":{"version":"0.1.4","\\u0076ersion":"0.1.4"},' +
        '"plugins":[{"name":"kindling","version":"0.1.4"}]}',
    );
    caseFixture.assertFails(
      caseFixture.runPreflight(),
      "duplicate JSON key 'version'",
    );
  });
  await subFixtureTest(t, 'escaped plugin key', (caseFixture) => {
    caseFixture.write(
      'plugins/kindling-claude-code/.claude-plugin/plugin.json',
      '{"name":"kindling","version":"0.1.4","\\u0076ersion":"0.1.4"}',
    );
    caseFixture.assertFails(
      caseFixture.runPreflight(),
      "duplicate JSON key 'version'",
    );
  });
  void fixture;
});

fixtureTest('schema version must be integer exactly one', async (fixture, t) => {
  const candidateCases = [
    ['boolean true', 'true'],
    ['decimal 1.0', '1.0'],
    ['exponent 1e0', '1e0'],
    ['string "1"', '"1"'],
    ['integer 2', '2'],
  ];
  for (const [name, raw] of candidateCases) {
    await subFixtureTest(t, `candidate ${name}`, (caseFixture) => {
      const candidate = { ...clone(caseFixture.candidate), schema_version: 1 };
      const text = JSON.stringify(candidate).replace(
        '"schema_version":1',
        `"schema_version":${raw}`,
      );
      fs.writeFileSync(caseFixture.candidatePath, text, 'utf8');
      const result = caseFixture.runPreflight([], { candidate: false });
      caseFixture.assertFails(
        result,
        'candidate: schema_version must be the integer 1',
      );
    });
  }
  const evidenceCases = [
    ['boolean false', 'false'],
    ['decimal 1.0', '1.0'],
    ['exponent 1e0', '1e0'],
    ['string "1"', '"1"'],
    ['integer 0', '0'],
  ];
  for (const [name, raw] of evidenceCases) {
    await subFixtureTest(t, `evidence ${name}`, (caseFixture) => {
      const evidence = { ...clone(caseFixture.evidence), schema_version: 1 };
      const text = JSON.stringify(evidence).replace(
        '"schema_version":1',
        `"schema_version":${raw}`,
      );
      fs.writeFileSync(caseFixture.evidencePath, text, 'utf8');
      const result = caseFixture.runPreflight([], { evidence: false });
      caseFixture.assertFails(
        result,
        'evidence: schema_version must be the integer 1',
      );
    });
  }
  void fixture;
});

fixtureTest('security acceptance requires accepted decision', async (fixture, t) => {
  for (const decision of ['hold', 'reject', 'rejected', 'accepted ']) {
    await subFixtureTest(t, decision, (caseFixture) => {
      const evidence = clone(caseFixture.evidence);
      evidence.records.security_acceptance.decision = decision;
      caseFixture.evidence = evidence;
      caseFixture.assertFails(
        caseFixture.runPreflight(),
        "security_acceptance: decision must be 'accepted'",
      );
    });
  }
  void fixture;
});

fixtureTest(
  'security requires disposition for every advisory and topic',
  async (fixture, t) => {
    for (const key of [...SECURITY_ADVISORIES, ...SECURITY_REVIEW_TOPICS]) {
      await subFixtureTest(t, key, (caseFixture) => {
        const evidence = clone(caseFixture.evidence);
        delete evidence.records.security_acceptance.dispositions[key];
        caseFixture.evidence = evidence;
        caseFixture.assertFails(
          caseFixture.runPreflight(),
          `security_acceptance: dispositions.${key} is missing`,
          'explicit human disposition',
        );
      });
    }
    void fixture;
  },
);

fixtureTest(
  'security disposition must be qualifying and human',
  async (fixture, t) => {
    for (const disposition of ['hold', 'reject', 'rejected']) {
      await subFixtureTest(t, disposition, (caseFixture) => {
        const evidence = clone(caseFixture.evidence);
        evidence.records.security_acceptance.dispositions[
          SECURITY_ADVISORIES[0]
        ].disposition = disposition;
        caseFixture.evidence = evidence;
        caseFixture.assertFails(caseFixture.runPreflight(), 'hold/reject blocks');
      });
    }
    await subFixtureTest(t, 'missing disposition', (caseFixture) => {
      const evidence = clone(caseFixture.evidence);
      delete evidence.records.security_acceptance.dispositions[
        SECURITY_ADVISORIES[0]
      ].disposition;
      caseFixture.evidence = evidence;
      caseFixture.assertFails(
        caseFixture.runPreflight(),
        'hold, reject or missing blocks',
      );
    });
    for (const key of ['decided_by', 'rationale', 'reference']) {
      await subFixtureTest(t, `placeholder ${key}`, (caseFixture) => {
        const evidence = clone(caseFixture.evidence);
        evidence.records.security_acceptance.dispositions[
          SECURITY_REVIEW_TOPICS[0]
        ][key] = 'TBD';
        caseFixture.evidence = evidence;
        caseFixture.assertFails(caseFixture.runPreflight(), 'not a placeholder');
      });
    }
    void fixture;
  },
);

fixtureTest('security dispositions inherit candidate binding', (fixture) => {
  for (const disposition of Object.values(
    fixture.evidence.records.security_acceptance.dispositions,
  )) {
    assert.equal('candidate_sha' in disposition, false);
    assert.equal('version' in disposition, false);
  }
  assertQualified(fixture.runPreflight());
  fixture.evidence.records.security_acceptance.candidate_sha = 'f'.repeat(40);
  fixture.assertFails(
    fixture.runPreflight(),
    'security_acceptance: candidate_sha must be',
  );
});

fixtureTest('local checks are required and must pass', async (fixture, t) => {
  await subFixtureTest(t, 'missing record', (caseFixture) => {
    const evidence = clone(caseFixture.evidence);
    delete evidence.records.local_checks;
    caseFixture.evidence = evidence;
    caseFixture.assertFails(
      caseFixture.runPreflight(),
      'local_checks: required evidence record is missing',
    );
  });
  for (const checkName of LOCAL_CHECKS) {
    await subFixtureTest(t, checkName, (caseFixture) => {
      const evidence = clone(caseFixture.evidence);
      evidence.records.local_checks.checks[checkName] = 'fail';
      caseFixture.evidence = evidence;
      caseFixture.assertFails(
        caseFixture.runPreflight(),
        `local_checks: checks.${checkName} must be 'pass'`,
      );
    });
  }
  void fixture;
});

fixtureTest(
  'publish preflight blocks missing package prerequisites',
  async (fixture, t) => {
    await subFixtureTest(t, 'missing record', (caseFixture) => {
      const evidence = clone(caseFixture.evidence);
      delete evidence.records.publish_preflight;
      caseFixture.evidence = evidence;
      caseFixture.assertFails(
        caseFixture.runPreflight(),
        'publish_preflight: required evidence record is missing',
      );
    });
    await subFixtureTest(t, 'blocked', (caseFixture) => {
      const evidence = clone(caseFixture.evidence);
      evidence.records.publish_preflight.crates['kindling-store'] = {
        outcome: 'blocked',
        reason: 'missing-package',
      };
      caseFixture.evidence = evidence;
      caseFixture.assertFails(
        caseFixture.runPreflight(),
        'dry-run is blocked/not passed (missing-package)',
        'prerequisite resolution is manual',
        'preflight never runs publish.sh',
      );
    });
    await subFixtureTest(t, 'failed crate', (caseFixture) => {
      const evidence = clone(caseFixture.evidence);
      evidence.records.publish_preflight.crates['kindling-store'] = {
        outcome: 'fail',
      };
      caseFixture.evidence = evidence;
      caseFixture.assertFails(
        caseFixture.runPreflight(),
        'dry-run failed; it is not passed',
      );
    });
    await subFixtureTest(t, 'top-level blocked', (caseFixture) => {
      const evidence = clone(caseFixture.evidence);
      evidence.records.publish_preflight.outcome = 'blocked';
      caseFixture.evidence = evidence;
      caseFixture.assertFails(
        caseFixture.runPreflight(),
        "publish_preflight: outcome must be 'pass'",
      );
    });
    void fixture;
  },
);

fixtureTest('publish preflight command is never executed', (fixture) => {
  const marker = path.join(fixture.tmp, 'publish-executed');
  const evidence = clone(fixture.evidence);
  evidence.records.publish_preflight.command = `touch ${marker}`;
  fixture.evidence = evidence;
  fixture.assertFails(
    fixture.runPreflight(),
    "publish_preflight: command must be 'DRY_RUN=1 scripts/publish.sh'",
    'never executed',
  );
  assert.equal(fs.existsSync(marker), false, 'publish preflight command was executed');
});

fixtureTest('package list alone is not a roundtrip', async (fixture, t) => {
  await subFixtureTest(t, 'missing roundtrip_ref', (caseFixture) => {
    const evidence = clone(caseFixture.evidence);
    delete evidence.records.packaged_crates_roundtrip.roundtrip_ref;
    caseFixture.evidence = evidence;
    caseFixture.assertFails(
      caseFixture.runPreflight(),
      'packaged_crates_roundtrip: roundtrip_ref',
    );
  });
  await subFixtureTest(t, 'same as evidence_ref', (caseFixture) => {
    const evidence = clone(caseFixture.evidence);
    evidence.records.packaged_crates_roundtrip.roundtrip_ref =
      evidence.records.packaged_crates_roundtrip.evidence_ref;
    caseFixture.evidence = evidence;
    caseFixture.assertFails(
      caseFixture.runPreflight(),
      'package list alone is not a round-trip',
    );
  });
  void fixture;
});

fixtureTest(
  'apfs controller ref is main or human-approved immutable',
  async (fixture, t) => {
    await subFixtureTest(t, 'feature ref without evidence', (caseFixture) => {
      const evidence = clone(caseFixture.evidence);
      evidence.records.apfs_report.workflow_ref = 'refs/heads/feature';
      caseFixture.evidence = evidence;
      caseFixture.assertFails(
        caseFixture.runPreflight(),
        "apfs_report: workflow_ref must be 'refs/heads/main'",
      );
    });
    await subFixtureTest(t, 'full GitHub workflow_ref for main', (caseFixture) => {
      const evidence = clone(caseFixture.evidence);
      evidence.records.apfs_report.workflow_ref =
        'eddacraft/kindling/.github/workflows/apfs-benchmark.yml@refs/heads/main';
      caseFixture.evidence = evidence;
      assertQualified(caseFixture.runPreflight());
    });
    await subFixtureTest(t, 'mutable controller evidence', (caseFixture) => {
      const evidence = clone(caseFixture.evidence);
      Object.assign(evidence.records.apfs_report, {
        workflow_ref: 'refs/heads/feature',
        controller_evidence: {
          ref: 'refs/heads/feature',
          approved_by: 'Synthetic Maintainer',
          reference: 'https://example.invalid/protected-ledger/controller',
        },
      });
      caseFixture.evidence = evidence;
      caseFixture.assertFails(
        caseFixture.runPreflight(),
        'must be an immutable 40-hex commit',
      );
    });
    await subFixtureTest(t, 'tag controller evidence', (caseFixture) => {
      const evidence = clone(caseFixture.evidence);
      Object.assign(evidence.records.apfs_report, {
        workflow_ref: 'refs/tags/controller-1',
        controller_evidence: {
          ref: 'refs/tags/controller-1',
          approved_by: 'Synthetic Maintainer',
          reference: 'https://example.invalid/protected-ledger/controller',
        },
      });
      caseFixture.evidence = evidence;
      assertQualified(caseFixture.runPreflight());
    });
    await subFixtureTest(t, 'candidate_ref equals controller', (caseFixture) => {
      const evidence = clone(caseFixture.evidence);
      evidence.records.apfs_report.workflow_ref =
        'eddacraft/kindling/.github/workflows/apfs-benchmark.yml@refs/heads/main';
      evidence.records.apfs_report.candidate_ref = 'refs/heads/main';
      caseFixture.evidence = evidence;
      caseFixture.assertFails(
        caseFixture.runPreflight(),
        'candidate_ref must be distinct from the controller',
      );
    });
    void fixture;
  },
);

fixtureTest('josh reference rejects placeholders', async (fixture, t) => {
  for (const value of ['TBD', 'CI', 'none']) {
    await subFixtureTest(t, value, (caseFixture) => {
      const evidence = clone(caseFixture.evidence);
      evidence.records.josh_authorization.reference = value;
      caseFixture.evidence = evidence;
      caseFixture.assertFails(
        caseFixture.runPreflight(),
        'josh_authorization: reference must be',
        'not a placeholder',
      );
    });
  }
  void fixture;
});

fixtureTest('built reflects candidate build independently', async (fixture, t) => {
  await subFixtureTest(t, 'unrelated local check failure', (caseFixture) => {
    const evidence = clone(caseFixture.evidence);
    evidence.records.local_checks.checks.cargo_test = 'fail';
    caseFixture.evidence = evidence;
    const payload = caseFixture.assertFails(
      caseFixture.runPreflight(),
      "local_checks: checks.cargo_test must be 'pass'",
    );
    assert.equal(payload.stages.built, 'yes');
    assert.equal(payload.stages.qualified, 'no');
  });
  await subFixtureTest(t, 'invalid candidate version', (caseFixture) => {
    const candidate = clone(caseFixture.candidate);
    candidate.version = 'not-a-version';
    const evidence = clone(caseFixture.evidence);
    evidence.version = 'not-a-version';
    caseFixture.candidate = candidate;
    caseFixture.evidence = evidence;
    const payload = caseFixture.assertFails(
      caseFixture.runPreflight(),
      'candidate: version must be X.Y.Z',
    );
    assert.equal(payload.stages.built, 'no');
  });
  void fixture;
});

fixtureTest('built requires valid enclosing identity', async (fixture, t) => {
  await subFixtureTest(t, 'evidence sha', (caseFixture) => {
    const evidence = clone(caseFixture.evidence);
    evidence.candidate_sha = 'f'.repeat(40);
    caseFixture.evidence = evidence;
    const payload = caseFixture.assertFails(
      caseFixture.runPreflight(),
      'evidence: candidate_sha must equal the candidate SHA',
    );
    assert.equal(payload.stages.built, 'no');
  });
  await subFixtureTest(t, 'evidence version', (caseFixture) => {
    const evidence = clone(caseFixture.evidence);
    evidence.version = '9.9.9';
    caseFixture.evidence = evidence;
    const payload = caseFixture.assertFails(
      caseFixture.runPreflight(),
      'evidence: version must equal the candidate version',
    );
    assert.equal(payload.stages.built, 'no');
  });
  void fixture;
});

test('git reads disable optional locks', () => {
  const original = {
    GIT_DIR: process.env.GIT_DIR,
    GIT_WORK_TREE: process.env.GIT_WORK_TREE,
    GIT_OPTIONAL_LOCKS: process.env.GIT_OPTIONAL_LOCKS,
  };
  process.env.GIT_DIR = '/must/not/be/used';
  process.env.GIT_WORK_TREE = '/must/not/be/used';
  process.env.GIT_OPTIONAL_LOCKS = '1';
  try {
    let captured;
    const completed = { status: 0, stdout: '', stderr: '' };
    const result = runGitMetadata('/must/not/be/used', ['status', '--porcelain'], {
      spawn: (command, args, options) => {
        captured = { command, args, options };
        return completed;
      },
    });
    assert.deepEqual(result, { returncode: 0, stdout: '', stderr: '' });
    assert.equal(captured.command, 'git');
    assert.deepEqual(captured.args, [
      '-C',
      '/must/not/be/used',
      'status',
      '--porcelain',
    ]);
    assert.equal(captured.options.shell, false);
    const env = captured.options.env;
    assert.equal(env.GIT_OPTIONAL_LOCKS, '0');
    assert.equal('GIT_DIR' in env, false);
    assert.equal('GIT_WORK_TREE' in env, false);
    assert.equal(gitEnvironment().GIT_OPTIONAL_LOCKS, '0');
  } finally {
    for (const [key, value] of Object.entries(original)) {
      if (value === undefined) delete process.env[key];
      else process.env[key] = value;
    }
  }
});

// ---------------------------------------------------------------------------
// Additional strict-parser, timestamp, and CLI parity regression coverage.
// ---------------------------------------------------------------------------

test('strict parser rejects escaped-equivalent duplicate keys at every depth', () => {
  for (const text of [
    '{"a":1,"\\u0061":2}',
    '{"outer":{"b":1,"\\u0062":2}}',
    '{"outer":[{"c":1,"\\u0063":2}]}',
    '{"\\u0073chema_version":1,"schema_version":1}',
  ]) {
    assert.throws(
      () => parseJson(text),
      (error) => error.name === 'DuplicateJSONKeyError',
      text,
    );
  }
});

test('strict parser preserves integer lexical form and finite numbers', () => {
  for (const raw of ['1', '-1', '0', '9007199254740993']) {
    const value = parseJson(raw);
    assert.equal(value.integer, true, raw);
    assert.equal(BigInt(value.bigint), BigInt(raw));
  }
  for (const raw of ['1.0', '1e0', '1E+0', '-0.0', '1e400', 'NaN', 'Infinity']) {
    const value = parseJson(raw);
    assert.equal(value.integer, false, raw);
  }
  for (const raw of ['1e400', 'NaN', 'Infinity', '-Infinity']) {
    const value = parseJson(raw);
    assert.equal(Number.isFinite(value.value), false, raw);
  }
  assert.equal(parseJson('true'), true);
  assert.equal(parseJson('false'), false);
  assert.throws(() => parseJson('{"n":01}'), /leading zero/);
  assert.throws(() => parseJson('\ufeff{}'), /unexpected token/);
});

fixtureTest('record checks separate booleans and non-finite numbers', async (fixture, t) => {
  await subFixtureTest(t, 'boolean run_id', (caseFixture) => {
    caseFixture.evidence.records.failpoint_matrix.run_id = true;
    caseFixture.assertFails(
      caseFixture.runPreflight(),
      'run_id must be a positive integer',
    );
  });
  await subFixtureTest(t, 'boolean runs', (caseFixture) => {
    caseFixture.evidence.records.ext4_gate.runs = true;
    caseFixture.assertFails(caseFixture.runPreflight(), 'runs must be 5');
  });
  await subFixtureTest(t, 'boolean median', (caseFixture) => {
    caseFixture.evidence.records.ext4_gate.median_p95_us['keyed-append-replay'] = true;
    caseFixture.assertFails(
      caseFixture.runPreflight(),
      'must be a number below 1000 microseconds',
    );
  });
  await subFixtureTest(t, 'NaN median', (caseFixture) => {
    const text = JSON.stringify(caseFixture.evidence).replace(
      '"keyed-append-replay":229.2',
      '"keyed-append-replay":NaN',
    );
    fs.writeFileSync(caseFixture.evidencePath, text, 'utf8');
    const result = caseFixture.runPreflight([], { evidence: false });
    caseFixture.assertFails(result, 'must be a number below 1000 microseconds');
  });
  await subFixtureTest(t, 'infinite median', (caseFixture) => {
    const text = JSON.stringify(caseFixture.evidence).replace(
      '"keyed-append-replay":229.2',
      '"keyed-append-replay":1e400',
    );
    fs.writeFileSync(caseFixture.evidencePath, text, 'utf8');
    const result = caseFixture.runPreflight([], { evidence: false });
    caseFixture.assertFails(result, 'must be a number below 1000 microseconds');
  });
  void fixture;
});

test('parsed objects are own-key and prototype safe', () => {
  const parsed = parseJson(
    '{"__proto__":{"polluted":true},"constructor":1,"toString":"own"}',
  );
  assert.equal(isJsonObject(parsed), true);
  assert.equal(Object.getPrototypeOf(parsed), null);
  assert.equal(Object.prototype.hasOwnProperty.call(parsed, '__proto__'), true);
  assert.equal(parsed.constructor.raw, '1');
  assert.equal(parsed.constructor.integer, true);
  assert.equal(parsed.toString, 'own');
  assert.equal({}.polluted, undefined);
  assert.deepEqual(Object.keys(parsed).sort(), ['__proto__', 'constructor', 'toString']);
});

fixtureTest('strict parser rejects malformed UTF-8 in candidate and manifests', async (fixture, t) => {
  await subFixtureTest(t, 'candidate', (caseFixture) => {
    const valid = Buffer.from(
      `{"schema_version":1,"candidate_sha":"${caseFixture.sha}",` +
        '"version":"0.5.0","bad":"',
      'utf8',
    );
    const invalid = Buffer.concat([
      valid,
      Buffer.from([0xff, 0xfe]),
      Buffer.from('"}', 'utf8'),
    ]);
    fs.writeFileSync(caseFixture.candidatePath, invalid);
    const result = caseFixture.runPreflight([], { candidate: false });
    assert.equal(result.status, 1);
    const payload = JSON.parse(result.stdout);
    assert.equal(payload.status, 'error');
    assert.match(payload.error, /not readable JSON/);
  });
  await subFixtureTest(t, 'package manifest', (caseFixture) => {
    const valid = Buffer.from('{"version":"0.5.0","bad":"', 'utf8');
    fs.writeFileSync(
      path.join(caseFixture.root, 'package.json'),
      Buffer.concat([valid, Buffer.from([0xc3, 0x28]), Buffer.from('"}', 'utf8')]),
    );
    const payload = caseFixture.assertFails(
      caseFixture.runPreflight(),
      'version: cannot read package.json',
    );
    assert.equal(payload.status, 'not_qualified');
  });
  void fixture;
});

test('timestamp parsing rejects rollover and requires a real timezone', () => {
  for (const value of [
    '2023-02-29T00:00:00Z',
    '2024-02-30T00:00:00Z',
    '2024-13-01T00:00:00Z',
    '2024-01-01T00:00:00',
    '2024-01-01T00:00:00+24:00',
    '2024-01-01T00:00:00+23:60',
    '2024-01-01T24:00:00Z',
    '2024-01-01T23:60:00Z',
    '2024-01-01T23:59:60Z',
    'not-a-time',
    '\ufeff2024-01-01T00:00:00Z',
  ]) {
    assert.throws(() => parseTimestamp(value), Error, value);
  }
  // Date-only values are valid ISO dates but carry no timezone.
  assert.throws(() => parseTimestamp('2024-01-01'), /timezone/);
});

test('timestamp parsing handles offsets, fractions, and zone rollover', () => {
  const utc = Date.UTC(2024, 0, 1, 0, 0, 0, 0) * 1000;
  assert.equal(Number(parseTimestamp('2024-01-01T00:00:00Z')), utc);
  assert.equal(Number(parseTimestamp('2024-01-01T00:00:00+00:00')), utc);
  assert.equal(Number(parseTimestamp('2023-12-31T19:00:00-05:00')), utc);
  assert.equal(Number(parseTimestamp('2024-01-01T01:00:00+01:00')), utc);
  assert.equal(
    Number(parseTimestamp('2024-01-01T00:00:00.123456+00:00')),
    utc + 123456,
  );
  assert.equal(
    Number(parseTimestamp('2024-01-01T00:00:00,123456+00:00')),
    utc + 123456,
  );
  // Match Python's offset normalization of out-of-range minute/second fields.
  assert.equal(
    Number(parseTimestamp('2024-01-01T00:00:00+01:60')),
    utc - 2 * 60 * 60 * 1000 * 1000,
  );
  // Fractional timezone fields are fractional seconds of the smallest unit.
  assert.equal(
    Number(parseTimestamp('2024-01-01T00:00:00+01.5')),
    utc - (60 * 60 * 1000 * 1000 + 500000),
  );
  assert.equal(
    Number(parseTimestamp('2024-01-01T00:00:00+01:02.5')),
    utc - (62 * 60 * 1000 * 1000 + 500000),
  );
  // CPython 3.11-3.13 return the UTC singleton whenever the offset's
  // whole-second part is zero, discarding the fractional part for either sign.
  for (const zone of [
    '+00:00.5',
    '-00:00.5',
    '+00:00.000001',
    '-00:00.000001',
    '+00:00:00.5',
    '+00.5',
    '+0000.5',
  ]) {
    assert.equal(
      Number(parseTimestamp(`2024-01-01T00:00:00${zone}`)),
      utc,
      zone,
    );
  }
  assert.equal(
    Number(parseTimestamp('2024-01-01T00:00:00+00:00:01.5')),
    utc - 1500000,
  );
  // Basic ISO forms accepted by datetime.fromisoformat.
  assert.equal(Number(parseTimestamp('20240101T000000Z')), utc);
  assert.equal(Number(parseTimestamp('2020-W53-7T00:00:00Z')), Date.UTC(2021, 0, 3) * 1000);
});

test('timestamp parsing matches CPython 3.11-3.13 fraction and whitespace forms', () => {
  const base = Date.UTC(2026, 11, 11, 13, 42, 25) * 1000;
  const whitespaceForms = [
    '',
    ' ',
    '\t',
    '\n',
    '\v',
    '\f',
    '\r',
    '\x1c',
    '\x1d',
    '\x1e',
    '\x1f',
  ];
  const zoneForms = [
    ['Z', 0],
    ['+00:00', 0],
    ['-00:00', 0],
    ['+01:00', 3600 * 1000 * 1000],
    ['-05:30', -(5 * 3600 + 30 * 60) * 1000 * 1000],
  ];
  const forms = [
    { prefix: '2026-12-11T13:42:25', implicitBasic: false },
    { prefix: '20261211T134225', implicitBasic: true },
  ];
  for (const { prefix, implicitBasic } of forms) {
    const styles = [
      (digits) => (digits === 0 ? '' : `.${'1'.repeat(digits)}`),
      (digits) => (digits === 0 ? '' : `,${'1'.repeat(digits)}`),
    ];
    if (implicitBasic) {
      styles.push((digits) => (digits === 0 ? '' : '1'.repeat(digits)));
    }
    for (const [styleIndex, style] of styles.entries()) {
      for (let digits = 0; digits <= 9; digits += 1) {
        const fraction = style(digits);
        // In the implicit basic form CPython treats one trailing digit as a
        // separator, not a fractional second.
        const ignoredBasicDigit =
          implicitBasic && styleIndex === 2 && digits === 1;
        const fractionMicros =
          digits === 0 || ignoredBasicDigit
            ? 0
            : Number(('1'.repeat(digits) + '000000').slice(0, 6));
        for (const whitespace of whitespaceForms) {
          for (const [zone, offsetMicros] of zoneForms) {
            const value = `${prefix}${fraction}${whitespace}${zone}`;
            // CPython 3.11-3.13 reject a 1-5 digit fraction followed by a
            // character before the zone; no fraction or 6+ digits accept it.
            const rejects =
              whitespace !== '' && digits >= 1 && digits <= 5;
            if (rejects) {
              assert.throws(() => parseTimestamp(value), Error, value);
            } else {
              assert.equal(
                Number(parseTimestamp(value)),
                base + fractionMicros - offsetMicros,
                value,
              );
            }
          }
        }
      }
    }
  }
});

test('fractional zero offsets preserve freshness and future-skew boundaries', () => {
  const now = BigInt(Date.UTC(2026, 0, 1)) * 1000n;
  assert.equal(MAX_FUTURE_SKEW_MICROS, 5n * 60n * 1000000n);

  const future = new RecordCheck(null, null, now, 7);
  future.timestamp(
    { observed_at: '2026-01-01T00:05:00-00:00.5' },
    'observed_at',
    'future_boundary',
    true,
  );
  assert.deepEqual(future.errors, []);

  const stale = new RecordCheck(null, null, now, 7);
  stale.timestamp(
    { observed_at: '2025-12-25T00:00:00+00:00.5' },
    'observed_at',
    'stale_boundary',
    true,
  );
  assert.deepEqual(stale.errors, []);
});

test('timestamp parsing rejects non-finite-like and over-precise date garbage', () => {
  for (const value of [
    '2024-01-01T00:00:00+99:99',
    '2024-01-01T00:00:00+00:00junk',
    '2024-01-01T00:00:00Zjunk',
    '2024-01-01T00:00:00+00:00:0',
    '2024-01-01T0:00:00Z',
    '2024-W53-1T00:00:00Z',
    '2024-W00-1T00:00:00Z',
  ]) {
    assert.throws(() => parseTimestamp(value), Error, value);
  }
});

test('cli rejects invalid ranges, unknown options, and commands', () => {
  for (const args of [
    ['--max-observation-age-days', '0'],
    ['--max-observation-age-days', '366'],
    ['--max-observation-age-days', '1.5'],
    ['--max-observation-age-days', 'abc'],
    ['--unknown-option'],
    ['not-a-command'],
  ]) {
    const result = spawnSync(process.execPath, [SCRIPT, ...args], {
      encoding: 'utf8',
      shell: false,
    });
    assert.equal(result.status, 2, `${args.join(' ')}\n${result.stderr}`);
    assert.equal(result.stdout, '');
    assert.match(result.stderr, /error:/);
  }
});

test('cli accepts negative numeric option values and reports range error', () => {
  const result = spawnSync(
    process.execPath,
    [SCRIPT, '--max-observation-age-days', '-1'],
    { encoding: 'utf8', shell: false },
  );
  assert.equal(result.status, 2);
  assert.match(result.stderr, /must be between 1 and 365/);
  assert.doesNotMatch(result.stderr, /expected one argument/);
});

test('cli accepts unique long-option abbreviations like argparse', () => {
  const result = spawnSync(
    process.execPath,
    [SCRIPT, '--repo-root', '/definitely/missing', '--cand', '/definitely/missing/c.json', '--json'],
    { encoding: 'utf8', shell: false },
  );
  assert.equal(result.status, 1);
  const payload = JSON.parse(result.stdout);
  assert.equal(payload.status, 'error');
});

test('cli json errors stay on stdout and usage errors on stderr', () => {
  const noArgs = spawnSync(process.execPath, [SCRIPT, '--json'], {
    cwd: os.tmpdir(),
    encoding: 'utf8',
    shell: false,
  });
  assert.equal(noArgs.status, 1);
  assert.doesNotThrow(() => JSON.parse(noArgs.stdout));
  assert.equal(noArgs.stderr, '');

  const usage = spawnSync(process.execPath, [SCRIPT, '--json=true'], {
    encoding: 'utf8',
    shell: false,
  });
  assert.equal(usage.status, 2);
  assert.equal(usage.stdout, '');
  assert.match(usage.stderr, /error:/);
});

test('parse args keeps defaults and candidate/evidence overrides', () => {
  const args = parseArgs([
    '--repo-root',
    '/tmp/example',
    '--candidate',
    'c.json',
    '--evidence',
    '/tmp/e.json',
    '--max-observation-age-days',
    '+7',
    '--json',
  ]);
  assert.equal(args.repoRoot, '/tmp/example');
  assert.equal(args.candidate, 'c.json');
  assert.equal(args.evidence, '/tmp/e.json');
  assert.equal(args.maxObservationAgeDays, 7);
  assert.equal(args.json, true);
  assert.equal(args.command, 'preflight');
  assert.throws(
    () => parseArgs(['--max-observation-age-days', '\ufeff7']),
    /invalid int value/,
  );
  assert.equal(
    parseArgs(['--max-observation-age-days', '١٢']).maxObservationAgeDays,
    12,
  );
  assert.equal(
    parseArgs(['--max-observation-age-days', '１２']).maxObservationAgeDays,
    12,
  );
});

test('plugin versions helper returns parse and duplicate errors', (t) => {
  const fixture = new ReleaseFixture();
  t.after(() => fixture.cleanup());
  const valid = actualPluginVersions(fixture.root);
  assert.deepEqual(valid, ['0.1.4', '0.1.4', '0.1.4', []]);
  fixture.write(
    '.claude-plugin/marketplace.json',
    '{"metadata":{"version":"0.1.4","version":"0.1.4"},' +
      '"plugins":[{"name":"kindling","version":"0.1.4"}]}',
  );
  const [, , , errors] = actualPluginVersions(fixture.root);
  assert.ok(errors.some((error) => error.includes('duplicate JSON key')));
});

test('json output matches Python ensure_ascii and sorted-key shape', () => {
  const output = stringifyJson(
    { z: 'é', a: [true, null, 'x'] },
    { indent: 2, sortKeys: true },
  );
  assert.equal(
    output,
    '{\n  "a": [\n    true,\n    null,\n    "x"\n  ],\n  "z": "\\u00e9"\n}',
  );
  assert.equal(pythonRepr("a'b"), '"a\'b"');
});
// ---------------------------------------------------------------------------
// Publish-script process mocks. These never invoke real cargo, a network, or
// a real sleep; the script is exercised with a stub PATH.
// ---------------------------------------------------------------------------

function publishProcessTest(name, fn) {
  test(name, { skip: process.platform === 'win32' }, (t) => {
    const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'kindling-publish-node-'));
    t.after(() => fs.rmSync(tmp, { recursive: true, force: true, maxRetries: 3 }));
    const stubDir = path.join(tmp, 'stub');
    fs.mkdirSync(stubDir);
    const cargoLog = path.join(tmp, 'cargo.log');
    const sleepLog = path.join(tmp, 'sleep.log');
    const cargo = path.join(stubDir, 'cargo');
    const sleep = path.join(stubDir, 'sleep');
    fs.writeFileSync(
      cargo,
      '#!/bin/sh\n' +
        'printf \'%s\\n\' "$*" >> "$CARGO_LOG"\n' +
        'if [ -n "${FAIL_MATCH:-}" ]; then\n' +
        '  case "$*" in\n' +
        '    *"$FAIL_MATCH"*) printf \'%s\\n\' "$FAIL_MESSAGE" >&2; ' +
        'exit "${FAIL_STATUS:-1}" ;;\n' +
        '  esac\n' +
        'fi\n' +
        "printf 'cargo ok\\n'\n" +
        'exit 0\n',
      'utf8',
    );
    fs.writeFileSync(
      sleep,
      '#!/bin/sh\nprintf \'%s\\n\' "$*" >> "$SLEEP_LOG"\nexit 0\n',
      'utf8',
    );
    fs.chmodSync(cargo, 0o755);
    fs.chmodSync(sleep, 0o755);

    function run({
      dryRun = '1',
      indexWait = '0',
      failMatch = '',
      failMessage = 'simulated cargo failure',
      failStatus = '1',
    } = {}) {
      fs.writeFileSync(cargoLog, '', 'utf8');
      fs.writeFileSync(sleepLog, '', 'utf8');
      const env = {
        ...process.env,
        PATH: `${stubDir}${path.delimiter}${process.env.PATH ?? ''}`,
        CARGO_LOG: cargoLog,
        SLEEP_LOG: sleepLog,
        DRY_RUN: dryRun,
        INDEX_WAIT: indexWait,
        FAIL_MATCH: failMatch,
        FAIL_MESSAGE: failMessage,
        FAIL_STATUS: failStatus,
      };
      const result = spawnSync('sh', [PUBLISH_SCRIPT], {
        env,
        encoding: 'utf8',
        shell: false,
      });
      const cargoCalls = fs
        .readFileSync(cargoLog, 'utf8')
        .split('\n')
        .filter(Boolean);
      const sleepCalls = fs
        .readFileSync(sleepLog, 'utf8')
        .split('\n')
        .filter(Boolean);
      return { result, cargoCalls, sleepCalls };
    }

    fn({ run, tmp });
  });
}

publishProcessTest('publish dry-run is one workspace invocation covering all eight crates', ({ run }) => {
  const script = fs.readFileSync(PUBLISH_SCRIPT, 'utf8');
  const block = /CRATES="\n([\s\S]*?)\n"/.exec(script);
  assert.ok(block, 'CRATES list must be present');
  assert.deepEqual(block[1].split(/\s+/), EXPECTED_PUBLISH_CRATES);
  assert.match(
    script,
    /cargo publish --dry-run --workspace --exclude kindling-bench/,
  );
  assert.doesNotMatch(script, /cargo publish --dry-run -p/);

  const { result, cargoCalls, sleepCalls } = run();
  assert.equal(result.status, 0, result.stdout + result.stderr);
  assert.deepEqual(cargoCalls, [
    'publish --dry-run --workspace --exclude kindling-bench',
  ]);
  assert.deepEqual(sleepCalls, []);
  assert.match(result.stdout, /^==> cargo publish --dry-run --workspace --exclude kindling-bench$/m);
  assert.match(result.stdout, /done\./);
  assert.doesNotMatch(result.stdout, /cargo publish -p/);
});

for (const [name, message, status] of [
  [
    'failed-to-select-version',
    "error: failed to select a version for the requirement `kindling-types = \"^0.5.0\"`",
    '101',
  ],
  [
    'missing-package',
    'error: no matching package named `kindling-types` found',
    '1',
  ],
  [
    'network-auth',
    'error: failed to get successful HTTP response: 403 Forbidden',
    '1',
  ],
  ['arbitrary failure', 'error: simulated cargo failure', '42'],
]) {
  publishProcessTest(`publish dry-run propagates ${name}`, ({ run }) => {
    const { result, cargoCalls, sleepCalls } = run({
      failMatch: '--workspace',
      failMessage: message,
      failStatus: status,
    });
    assert.equal(Number(status) === 0, false);
    assert.equal(result.status, Number(status), result.stdout + result.stderr);
    assert.ok(
      result.stderr.includes(message),
      `stderr must contain ${JSON.stringify(message)}:\n${result.stderr}`,
    );
    assert.doesNotMatch(result.stdout, /done\./);
    assert.deepEqual(cargoCalls, [
      'publish --dry-run --workspace --exclude kindling-bench',
    ]);
    assert.deepEqual(sleepCalls, []);
  });
}

publishProcessTest('real publish keeps crate order and indexing sleeps', ({ run }) => {
  const { result, cargoCalls, sleepCalls } = run({ dryRun: '0', indexWait: '7' });
  assert.equal(result.status, 0, result.stdout + result.stderr);
  assert.deepEqual(
    cargoCalls,
    EXPECTED_PUBLISH_CRATES.map((crate) => `publish -p ${crate}`),
  );
  assert.deepEqual(sleepCalls, Array(EXPECTED_PUBLISH_CRATES.length).fill('7'));
  assert.match(result.stdout, /done\./);
});

publishProcessTest('real publish stops at the failed crate without later sleeps', ({ run }) => {
  const { result, cargoCalls, sleepCalls } = run({
    dryRun: '0',
    indexWait: '7',
    failMatch: 'kindling-service',
    failMessage: 'error: simulated publish failure',
    failStatus: '42',
  });
  assert.equal(result.status, 42, result.stdout + result.stderr);
  assert.deepEqual(cargoCalls, [
    'publish -p kindling-types',
    'publish -p kindling-store',
    'publish -p kindling-provider',
    'publish -p kindling-service',
  ]);
  assert.deepEqual(sleepCalls, ['7', '7', '7']);
  assert.doesNotMatch(result.stdout, /done\./);
  assert.match(result.stderr, /simulated publish failure/);
});
