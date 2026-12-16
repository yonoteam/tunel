import { expect, test } from 'vitest';
import { chmodSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { spawnSync } from 'node:child_process';
import path from 'node:path';

const root = path.resolve(import.meta.dirname, '../..');
let serial = 0;
const clean = () => ({ vulnerabilities: { found: false, count: 0, list: [] }, warnings: {} });
function adapter({ report = clean(), status = 0, raw, db } = {}) {
  const dir = path.join(root, 'tmp', 't', `audit-adapter-${process.pid}-${++serial}`);
  mkdirSync(dir, { recursive: true });
  writeFileSync(path.join(dir, 'report.json'), raw ?? JSON.stringify(report));
  const command = path.join(dir, 'cargo');
  writeFileSync(command, '#!/bin/sh\nprintf "%s\\n" "$*" > "$FAKE_AUDIT_DIR/argv"\ncat "$FAKE_AUDIT_DIR/report.json"\nexit "$FAKE_AUDIT_STATUS"\n');
  chmodSync(command, 0o755);
  const env = { ...process.env, PATH: `${dir}:${process.env.PATH}`, FAKE_AUDIT_DIR: dir, FAKE_AUDIT_STATUS: String(status) };
  delete env.CARGO_AUDIT_DB;
  if (db !== undefined) env.CARGO_AUDIT_DB = db;
  const result = spawnSync(process.execPath, ['scripts/check-rust-advisories.mjs'], { cwd: root, env, encoding: 'utf8' });
  return { ...result, argv: readFileSync(path.join(dir, 'argv'), 'utf8') };
}
test('runs the real audit protocol and preserves its complete clean report', () => {
  const result = adapter();
  expect(result.status, result.stderr).toBe(0);
  expect(result.argv).toBe('audit --json\n');
  expect(result.stdout).toContain(JSON.stringify(clean()));
});
test('redirects only the writable audit database when requested', () => {
  expect(adapter({ db: '/fixture/audit db' }).argv).toBe('audit --json --db /fixture/audit db\n');
});
test('findings fail even if the auditor exits zero, with complete finding evidence', () => {
  const report = clean(); report.warnings.unmaintained = [{ package: { name: 'old', version: '1.0.0' } }];
  const result = adapter({ report });
  expect(result.status).toBe(1);
  expect(result.stdout).toContain(JSON.stringify(report));
  expect(result.stderr).toContain('warnings.unmaintained');
});
test('a vulnerability fails with the full report when cargo audit exits one', () => {
  const report = clean(); report.vulnerabilities = { found: true, count: 1, list: [{ advisory: { id: 'EXAMPLE' } }] };
  const result = adapter({ report, status: 1 });
  expect(result.status).toBe(1);
  expect(result.stdout).toContain(JSON.stringify(report));
  expect(result.stderr).toContain('vulnerabilities');
});
test('refuses unexpected auditor exit codes and malformed JSON', () => {
  for (const raw of [undefined, '{}', 'not JSON']) {
    const result = adapter({ status: 7, raw });
    expect(result.stderr).toContain('cargo audit exited 7, not the expected 0');
    if (raw !== undefined) expect(result.stdout).toContain(raw);
  }
  expect(adapter({ raw: 'not JSON' }).stderr).toContain('did not produce valid JSON');
});
