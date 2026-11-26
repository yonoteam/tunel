#!/usr/bin/env node

// The daemon's lock order requires registry before shims. Shared borrows
// alone cannot enforce it: `RegistryGate::with`/`try_with` take `&self`, and
// a closure can also capture `&Cp` through `self` or `cp` and access its
// interior-mutable fields. Such a capture permits additional lock acquisitions
// without a conflicting borrow. A registry closure captured `self` despite
// the documented lock order, so comments alone did not enforce this constraint.
//
// This textual gate masks comments, strings and characters, then rejects
// whole `self` or `cp` tokens in registry transaction arguments. Track nested
// block comments, raw-string hash counts and byte prefixes. Distinguish
// character literals from lifetimes such as `&'a str` to avoid masking code.
//
// Owner modules can receive a bound `registry` or `gate` parameter rather
// than access `self.registry`. Requiring a preceding dot once reduced the
// site count from 33 to 30 after relocation while reporting no violations.
// Match receivers whose final identifier contains `registry` or `gate`,
// including bare names and `approvals_gate`. The `MIN_SITES` floor also fails
// on lost matches, since a rename can evade this receiver-name heuristic.
//
// The `promote_within(registry, shims, ...)` transaction intentionally reads
// shims. Comparing connection registration time with the overwritten state
// outside the registry lock would introduce a check-then-act race. The
// associated function names both tables in its signature instead of giving
// the closure access to all of `Cp`. Renaming a receiver cannot widen that
// signature's access. A report of zero captures does not show that no registry
// closure reaches the shims.
//
// Limits:
// - Aliases such as `let d = self; ... registry.with(|r| d.shims...)` evade
//   this check. It detects accidental captures, not deliberate circumvention.
// - The masker approximates Rust's lexer. Unusual raw-byte-string hash counts
//   or numeric suffixes can confuse it and hide code. Lifetime annotations
//   and raw strings with unbalanced internal quotes are covered by probes
//   in `tmp/gate-hardening-probe/` because both once caused masking failures.
//
// - Receiver names do not establish types. Per-model stop-serialization locks
//   returned by `stop_gate()` also have local names such as `gate`. Their
//   `.lock()` calls do not match, but a future `.with()` or `.try_with()`
//   method on any unrelated gate would inflate the count. That could hide
//   lost registry coverage above `MIN_SITES`, so a passing count alone is
//   insufficient evidence of complete coverage. A textual check cannot resolve
//   receiver types. No current call site triggers this over-counting.
//
// The `\s*` expressions around the dot match newlines. Running the pattern
// against a real receiver split across `self`, `.registry` and `.with(` on
// three lines confirmed this match.

import { readFileSync, readdirSync } from 'node:fs';
import { dirname, join, relative, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const repoRoot = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const srcRoot = join(repoRoot, 'crates', 'tunel-cp', 'src');

// Include bound parameters in owner modules, not only `self.registry` access.
const CALL_RE = /\b\w*(?:registry|gate)\w*\s*\.\s*(?:try_)?with\s*\(/gi;
const TOKEN_RE = /\b(?:self|cp)\b/g;

// The gate fails when receiver renames or scanner changes reduce coverage below
// this floor. Never lower it merely to make a failing run pass: investigate the drop.
// Raise it after verifying added transactions, and leave it unchanged for relocations.
// Enumeration after dictation integration verified 140 sites. The earlier
// pre-decomposition floor of 36 allowed more than a hundred sites to disappear
// without failure. The count includes compiled Rust fixture sites that
// exercise this scanner. JavaScript walkthrough fixtures add no sites.
const MIN_SITES = 140;

// Require a character or escape followed by a closing quote. Treating a bare
// lifetime such as `'a` as a string opener would mask the remaining closure
// body and hide captures. The escapes include `\xNN` and `\u{...}`.
const CHAR_LIT_RE =
  /^'(?:\\(?:['"\\0nrt]|x[0-9a-fA-F]{2}|u\{[0-9a-fA-F]{1,6}\})|[^'\\\n])'/;

function listRustFiles(dir) {
  const out = [];
  for (const entry of readdirSync(dir, { withFileTypes: true }).sort((a, b) =>
    a.name.localeCompare(b.name),
  )) {
    const full = join(dir, entry.name);
    if (entry.isDirectory()) {
      out.push(...listRustFiles(full));
    } else if (entry.isFile() && entry.name.endsWith('.rs')) {
      out.push(full);
    }
  }
  return out;
}

function isIdentChar(ch) {
  return /[A-Za-z0-9_]/.test(ch ?? '');
}

// Preserve source length and newline positions while masking comments and
// literals. Matching only unmasked code avoids false captures, while aligned
// offsets still identify each violation's original source line.
function maskSource(src) {
  const n = src.length;
  let out = '';
  let i = 0;
  while (i < n) {
    const c = src[i];
    const c2 = i + 1 < n ? src[i + 1] : '';
    const prevIsIdent = i > 0 ? isIdentChar(src[i - 1]) : false;

    if (c === '/' && c2 === '/') {
      while (i < n && src[i] !== '\n') {
        out += ' ';
        i++;
      }
      continue;
    }

    // Rust block comments can nest.
    if (c === '/' && c2 === '*') {
      let depth = 1;
      out += '  ';
      i += 2;
      while (i < n && depth > 0) {
        if (src[i] === '/' && src[i + 1] === '*') {
          out += '  ';
          i += 2;
          depth++;
          continue;
        }
        if (src[i] === '*' && src[i + 1] === '/') {
          out += '  ';
          i += 2;
          depth--;
          continue;
        }
        out += src[i] === '\n' ? '\n' : ' ';
        i++;
      }
      continue;
    }

    // Raw strings require the closing quote's hash count to match the opener.
    if (!prevIsIdent) {
      const rawMatch = /^(b?r)(#*)"/.exec(src.slice(i, i + 64));
      if (rawMatch) {
        const hashes = rawMatch[2];
        const openLen = rawMatch[1].length + hashes.length + 1;
        for (let k = 0; k < openLen; k++) {
          out += src[i + k] === '\n' ? '\n' : ' ';
        }
        i += openLen;
        const closer = '"' + hashes;
        while (i < n && !src.startsWith(closer, i)) {
          out += src[i] === '\n' ? '\n' : ' ';
          i++;
        }
        for (let k = 0; k < closer.length && i < n; k++) {
          out += ' ';
          i++;
        }
        continue;
      }
    }

    if (!prevIsIdent && (c === '"' || (c === 'b' && c2 === '"'))) {
      let k = i;
      if (c === 'b') {
        out += ' ';
        k++;
      }
      out += ' ';
      k++;
      let escaped = false;
      while (k < n) {
        const ch = src[k];
        out += ch === '\n' ? '\n' : ' ';
        if (escaped) {
          escaped = false;
        } else if (ch === '\\') {
          escaped = true;
        } else if (ch === '"') {
          k++;
          break;
        }
        k++;
      }
      i = k;
      continue;
    }

    // Keep lifetimes such as `'static` and `'_` unmasked, while masking
    // ordinary and byte-prefixed character literals.
    if (!prevIsIdent && (c === "'" || (c === 'b' && c2 === "'"))) {
      const quoteAt = c === 'b' ? i + 1 : i;
      const m = CHAR_LIT_RE.exec(src.slice(quoteAt, quoteAt + 10));
      if (m) {
        const len = (quoteAt - i) + m[0].length;
        for (let k = 0; k < len; k++) out += ' ';
        i += len;
        continue;
      }
    }

    out += c;
    i++;
  }
  return out;
}

// Call only on masked text so literal and comment parentheses cannot affect
// the nesting count.
function closureEnd(masked, openParenIndex) {
  let depth = 0;
  for (let i = openParenIndex; i < masked.length; i++) {
    if (masked[i] === '(') depth++;
    else if (masked[i] === ')') {
      depth--;
      if (depth === 0) return i;
    }
  }
  return masked.length - 1;
}

function lineAt(src, index) {
  let line = 1;
  for (let i = 0; i < index; i++) {
    if (src[i] === '\n') line++;
  }
  return line;
}

let sites = 0;
const violations = [];

for (const file of listRustFiles(srcRoot)) {
  const original = readFileSync(file, 'utf8');
  const masked = maskSource(original);
  const relPath = relative(repoRoot, file);

  CALL_RE.lastIndex = 0;
  let m;
  while ((m = CALL_RE.exec(masked)) !== null) {
    sites++;
    const openParenIndex = m.index + m[0].length - 1;
    const end = closureEnd(masked, openParenIndex);
    const maskedBody = masked.slice(openParenIndex, end + 1);
    const rawBody = original.slice(openParenIndex, end + 1);
    const bodyLine = lineAt(masked, openParenIndex);

    TOKEN_RE.lastIndex = 0;
    let tm;
    while ((tm = TOKEN_RE.exec(maskedBody)) !== null) {
      const line = bodyLine + maskedBody.slice(0, tm.index).split('\n').length - 1;
      const ctx = rawBody
        .slice(Math.max(0, tm.index - 40), tm.index + 40)
        .replace(/\n/g, ' ');
      violations.push({ file: relPath, line, ctx });
    }
  }
}

console.log(`${sites} registry transaction site(s) under ${relative(repoRoot, srcRoot)}`);

if (violations.length > 0) {
  console.log(
    `${violations.length} \`self\`/\`cp\` mention(s) inside registry closures:`,
  );
  for (const { file, line, ctx } of violations) {
    console.log(`  ${file}:${line}: ...${ctx}...`);
  }
  process.exitCode = 1;
} else {
  console.log('no `self` or `cp` inside any registry closure');
}

if (sites < MIN_SITES) {
  console.log(
    `only ${sites} site(s) found, below the floor of ${MIN_SITES} — CALL_RE is ` +
      'seeing fewer registry transactions than it used to, which is how it went ' +
      'blind to three of them last time. If this run genuinely moved transactions ' +
      'rather than hiding them from the pattern, update MIN_SITES deliberately; ' +
      'do not lower it to make a failing run pass without checking why first.',
  );
  process.exitCode = 1;
}
