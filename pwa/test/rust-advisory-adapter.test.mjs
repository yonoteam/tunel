import { expect, test } from 'vitest';
import { chmodSync, mkdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { spawnSync } from 'node:child_process';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const repoRoot = resolve(dirname(fileURLToPath(import.meta.url)), '..', '..');
const cratesIoSource = 'registry+https://github.com/rust-lang/crates.io-index';
const tunneldId = 'path+file:///workspace/crates/tunneld#0.1.0';
const webPushId = `${cratesIoSource}#web-push@0.10.4`;
const jwtSimpleId = `${cratesIoSource}#jwt-simple@0.11.9`;
const rsaId = `${cratesIoSource}#rsa@0.7.2`;
const id = (name, version) => `${cratesIoSource}#${name}@${version}`;
const k256Id = id('k256', '0.13.4');
const p256Id = id('p256', '0.13.2');
const p384Id = id('p384', '0.13.1');
const ecdsaId = id('ecdsa', '0.16.9');
const primeorderId = id('primeorder', '0.13.6');
const ellipticCurveId = id('elliptic-curve', '0.13.8');
const bigintId = id('crypto-bigint', '0.5.5');
const normal = (pkg) => ({ pkg, dep_kinds: [{ kind: null, target: null }] });
const exactArgv = [
  '4\tmetadata\t--locked\t--format-version\t1',
  '2\taudit\t--json',
].join('\n') + '\n';

const rsaVulnerability = {
  advisory: {
    id: 'RUSTSEC-2023-0071',
    title: 'Marvin Attack: potential key recovery through timing sidechannels',
  },
  package: { name: 'rsa', version: '0.7.2' },
};
const bigintVulnerability = {
  advisory: {
    id: 'RUSTSEC-2026-0387',
    title: 'Multiple timing variability issues in operations intended to be constant-time',
  },
  package: { name: 'crypto-bigint', version: '0.5.5' },
};

const accepted = {
  metadata: {
    packages: [
      { id: tunneldId, name: 'tunneld', version: '0.1.0', source: null },
      { id: webPushId, name: 'web-push', version: '0.10.4', source: cratesIoSource },
      { id: jwtSimpleId, name: 'jwt-simple', version: '0.11.9', source: cratesIoSource },
      { id: rsaId, name: 'rsa', version: '0.7.2', source: cratesIoSource },
      { id: k256Id, name: 'k256', version: '0.13.4', source: cratesIoSource },
      { id: p256Id, name: 'p256', version: '0.13.2', source: cratesIoSource },
      { id: p384Id, name: 'p384', version: '0.13.1', source: cratesIoSource },
      { id: ecdsaId, name: 'ecdsa', version: '0.16.9', source: cratesIoSource },
      { id: primeorderId, name: 'primeorder', version: '0.13.6', source: cratesIoSource },
      { id: ellipticCurveId, name: 'elliptic-curve', version: '0.13.8', source: cratesIoSource },
      { id: bigintId, name: 'crypto-bigint', version: '0.5.5', source: cratesIoSource },
    ],
    resolve: { nodes: [
      { id: tunneldId, deps: [normal(webPushId), {
        pkg: p256Id, dep_kinds: [{ kind: null, target: null }, { kind: 'dev', target: null }],
      }] },
      { id: webPushId, deps: [normal(jwtSimpleId)] },
      { id: jwtSimpleId, deps: [normal(rsaId), normal(k256Id), normal(p256Id), normal(p384Id)] },
      { id: rsaId, deps: [] },
      { id: k256Id, deps: [normal(ecdsaId), normal(ellipticCurveId)] },
      { id: p256Id, deps: [normal(ecdsaId), normal(ellipticCurveId), normal(primeorderId)] },
      { id: p384Id, deps: [normal(ecdsaId), normal(ellipticCurveId), normal(primeorderId)] },
      { id: ecdsaId, deps: [normal(ellipticCurveId)] },
      { id: primeorderId, deps: [normal(ellipticCurveId)] },
      { id: ellipticCurveId, deps: [normal(bigintId)] },
      { id: bigintId, deps: [] },
    ] },
  },
  audit: {
    vulnerabilities: { found: true, count: 2, list: [bigintVulnerability, rsaVulnerability] },
    warnings: { yanked: [{
      kind: 'yanked',
      advisory: null,
      package: { name: 'yanked-package', version: '1.2.3' },
    }] },
  },
};

let invocation = 0;

function runAdapter(options = {}) {
  invocation += 1;
  const testDir = resolve(
    repoRoot,
    'tmp',
    `rust-advisory-adapter-${process.pid}-${invocation}`,
  );
  const fakeCargo = resolve(testDir, 'cargo');
  const argvLog = resolve(testDir, 'argv.log');
  mkdirSync(testDir, { recursive: true });
  writeFileSync(fakeCargo, `#!/usr/bin/env bash
set -u
printf '%s' "$#" >>"$FAKE_CARGO_ARGV_LOG"
for arg in "$@"; do printf '\\t%s' "$arg" >>"$FAKE_CARGO_ARGV_LOG"; done
printf '\\n' >>"$FAKE_CARGO_ARGV_LOG"
case "$*" in
  'metadata --locked --format-version 1')
    printf '%s' "\${FAKE_CARGO_METADATA-}"
    exit "\${FAKE_CARGO_METADATA_STATUS:-0}"
    ;;
  'audit --json')
    printf '%s' "\${FAKE_CARGO_AUDIT-}"
    exit "\${FAKE_CARGO_AUDIT_STATUS:-1}"
    ;;
  *)
    printf 'unexpected cargo argv: %s\\n' "$*" >&2
    exit 64
    ;;
esac
`);
  chmodSync(fakeCargo, 0o755);

  try {
    const result = spawnSync('node', ['scripts/check-rust-advisories.mjs'], {
      cwd: repoRoot,
      encoding: 'utf8',
      env: {
        ...process.env,
        PATH: `${testDir}:${process.env.PATH}`,
        FAKE_CARGO_ARGV_LOG: argvLog,
        FAKE_CARGO_METADATA: options.metadata ?? JSON.stringify(accepted.metadata),
        FAKE_CARGO_METADATA_STATUS: String(options.metadataStatus ?? 0),
        FAKE_CARGO_AUDIT: options.audit ?? JSON.stringify(accepted.audit),
        FAKE_CARGO_AUDIT_STATUS: String(options.auditStatus ?? 1),
      },
    });
    return {
      ...result,
      argv: readFileSync(argvLog, 'utf8'),
    };
  } finally {
    rmSync(testDir, { recursive: true, force: true });
  }
}

function expectFailure(options, diagnostic, argv = exactArgv) {
  const result = runAdapter(options);
  expect(result.status).toBe(1);
  expect(result.stdout).toBe('');
  expect(result.stderr).toMatch(diagnostic);
  expect(result.argv).toBe(argv);
}

test('adapter invokes exact Cargo commands and renders accepted warnings', () => {
  const result = runAdapter();
  expect(result.status).toBe(0);
  expect(result.argv).toBe(exactArgv);
  expect(result.stdout).toContain('RUSTSEC WARNING yanked yanked-package 1.2.3\n');
  expect(result.stdout).toContain(
    'ACCEPTED GUARDED EXCEPTION RUSTSEC-2023-0071 rsa 0.7.2: ES256-only Web Push path; exact dependency graph verified\n',
  );
  expect(result.stdout).toContain(
    'ACCEPTED GUARDED EXCEPTION RUSTSEC-2026-0387 crypto-bigint 0.5.5: reachable through the VAPID ES256 signing path (p256 0.13); deferred, exact dependency graph verified\n',
  );
  expect(result.stderr).toBe('');
});

for (const [label, options, diagnostic] of [
  ['malformed metadata JSON', { metadata: '{not json' }, /cargo metadata did not produce valid JSON/i],
  ['missing metadata JSON', { metadata: '' }, /cargo metadata did not produce valid JSON/i],
  ['malformed audit JSON', { audit: '{not json' }, /cargo audit did not produce valid JSON/i],
  ['missing audit JSON', { audit: '' }, /cargo audit did not produce valid JSON/i],
]) {
  test(`adapter exits nonzero for ${label}`, () => {
    expectFailure(options, diagnostic);
  });
}

test('adapter exits nonzero when cargo audit says both guarded exceptions are stale', () => {
  expectFailure(
    { auditStatus: 0 },
    /cargo audit exited 0: both guarded exceptions are stale and must be removed/i,
  );
});

for (const [label, remaining, stale] of [
  ['rsa', bigintVulnerability, 'RUSTSEC-2023-0071'],
  ['crypto-bigint', rsaVulnerability, 'RUSTSEC-2026-0387'],
]) {
  test(`adapter exits nonzero naming the stale ${label} exception when only the other remains`, () => {
    const audit = structuredClone(accepted.audit);
    audit.vulnerabilities = { found: true, count: 1, list: [remaining] };
    expectFailure({ audit: JSON.stringify(audit) }, new RegExp(`stale exception: ${stale}`));
  });
}

test('adapter exits nonzero for an unexpected cargo audit exit', () => {
  expectFailure({ auditStatus: 7 }, /cargo audit exited 7, not the expected 1/i);
});

test('adapter exits nonzero when cargo metadata fails', () => {
  expectFailure(
    { metadataStatus: 9 },
    /cargo metadata exited 9/i,
    '4\tmetadata\t--locked\t--format-version\t1\n',
  );
});

test('adapter exits nonzero when the real policy rejects Cargo metadata', () => {
  const metadata = structuredClone(accepted.metadata);
  metadata.packages.find((pkg) => pkg.name === 'rsa').source = null;
  expectFailure({ metadata: JSON.stringify(metadata) }, /rsa has the exact crates.io registry source/i);
});
