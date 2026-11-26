#!/usr/bin/env node

import { spawnSync } from 'node:child_process';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { evaluateRustAdvisoryPolicy } from './rust-advisory-policy.mjs';

const repoRoot = resolve(dirname(fileURLToPath(import.meta.url)), '..');

function run(command, args) {
  const result = spawnSync(command, args, {
    cwd: repoRoot,
    encoding: 'utf8',
    maxBuffer: 32 * 1024 * 1024,
  });
  if (result.error) throw new Error(`could not run ${command}: ${result.error.message}`);
  if (result.signal) throw new Error(`${command} was terminated by ${result.signal}`);
  if (result.stderr) process.stderr.write(result.stderr);
  return result;
}

function parse(output, command) {
  try {
    return JSON.parse(output);
  } catch (error) {
    throw new Error(`${command} did not produce valid JSON: ${error.message}`);
  }
}

try {
  // The resident sandbox mounts `~/.cargo` read-only, so the default database
  // fetch can fail before scanning crates. The `CARGO_AUDIT_DB` override selects a writable
  // cache location. RustSec is fetched on every run regardless of that location.
  // With the override unset, the command remains `cargo audit --json`.
  const dbArgs = process.env.CARGO_AUDIT_DB ? ['--db', process.env.CARGO_AUDIT_DB] : [];
  const auditResult = run('cargo', ['audit', '--json', ...dbArgs]);
  // Keep the original report in the gate log, including findings on failure.
  process.stdout.write(auditResult.stdout);
  if (auditResult.status !== 0 && auditResult.status !== 1) {
    throw new Error(`cargo audit exited ${auditResult.status}, not the expected 0`);
  }
  evaluateRustAdvisoryPolicy(parse(auditResult.stdout, 'cargo audit'));
  if (auditResult.status !== 0) throw new Error(`cargo audit exited ${auditResult.status}, not the expected 0`);
  console.log('cargo audit: zero vulnerabilities and zero warnings');
} catch (error) {
  console.error(error.message);
  process.exitCode = 1;
}
