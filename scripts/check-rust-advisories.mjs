#!/usr/bin/env node

import { spawnSync } from 'node:child_process';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import {
  evaluateRustAdvisoryPolicy,
  formatRustAdvisoryWarning,
} from './rust-advisory-policy.mjs';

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
  const metadataResult = run('cargo', ['metadata', '--locked', '--format-version', '1']);
  if (metadataResult.status !== 0) {
    throw new Error(`cargo metadata exited ${metadataResult.status}`);
  }

  // `cargo audit` writes its advisory database under `$CARGO_HOME` by default,
  // which a resident cannot do: residents run under `ProtectHome=read-only`, so
  // `~/.cargo` is mounted read-only and the fetch fails before a crate is
  // scanned. `CARGO_AUDIT_DB` redirects it. The database is a cache re-fetched
  // from RustSec on every run, so moving it changes where this can run, not
  // what it checks. Unset, the command line is exactly what it always was.
  const dbArgs = process.env.CARGO_AUDIT_DB ? ['--db', process.env.CARGO_AUDIT_DB] : [];
  const auditResult = run('cargo', ['audit', '--json', ...dbArgs]);
  if (auditResult.status === 0) {
    throw new Error('cargo audit exited 0: both guarded exceptions are stale and must be removed');
  }
  if (auditResult.status !== 1) {
    throw new Error(`cargo audit exited ${auditResult.status}, not the expected 1`);
  }

  const result = evaluateRustAdvisoryPolicy(
    parse(metadataResult.stdout, 'cargo metadata'),
    parse(auditResult.stdout, 'cargo audit'),
  );
  for (const warning of result.warnings) {
    console.log(formatRustAdvisoryWarning(warning));
  }
  console.log('ACCEPTED GUARDED EXCEPTION RUSTSEC-2023-0071 rsa 0.7.2: ES256-only Web Push path; exact dependency graph verified');
  console.log('ACCEPTED GUARDED EXCEPTION RUSTSEC-2026-0387 crypto-bigint 0.5.5: reachable through the VAPID ES256 signing path (p256 0.13); deferred, exact dependency graph verified');
} catch (error) {
  console.error(error.message);
  process.exitCode = 1;
}
