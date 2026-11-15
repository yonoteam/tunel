#!/usr/bin/env node

// `crates/tunel-cp/src/daemon/mod.rs` documents a lock order: registry
// before shims, never the reverse. Safe Rust has no way to enforce that
// ordering by itself. `RegistryGate::with`/`try_with` take `&self`, and a
// closure that also captures `self: &Cp` (or a local bound to it, `cp`) is a
// second *shared* borrow; every field of `Cp` a closure might reach that way
// is interior-mutable, and two shared borrows never conflict no matter how
// they nest. The borrow checker has nothing to say about "these two locks
// must not be taken in this order" — that is a discipline enforced by
// comments, not by the type system, and comments alone did not hold: this
// gate exists because a registry closure had already drifted to capture
// `self` before it was caught.
//
// So this is a textual check, run at every `make check`, rather than a
// compiler guarantee: mask every comment (line and nested block) and every
// string/char literal in a file — tracking raw-string hash counts
// (`r#"..."#`, `r##"..."##`, byte-prefixed forms) and only treating a `'` as
// a char-literal opener when what follows actually has that shape, so a
// lifetime like `&'a str` or a bare `'a` is left alone — then scan what's
// left for every registry-transaction call site and fail if the closure
// argument mentions `self` or `cp` as a whole token.
//
// The daemon decomposition moves `RegistryGate::with`/`try_with` transactions
// out of `Cp`'s own methods and into owner modules (`trace.rs` and beyond),
// where the gate is reached through a bound parameter — `registry.with(...)`,
// not `self.registry.with(...)`. An earlier version of `CALL_RE` matched only
// `.registry.with(`/`.registry.try_with(` — a literal dot before the word
// `registry` — and so went blind to every transaction that moved: the site
// count silently dropped from 33 to 30 in the task that first relocated one,
// with the gate still printing "0 hits" throughout, because a call site it
// cannot see is a call site it cannot check. `CALL_RE` now matches the method
// call on *any* receiver whose final identifier segment contains `registry`
// or `gate` — covering `self.registry.with(`, a bare `registry.with(`,
// `gate.with(`, `self.gate.try_with(`, and a future owner's
// `approvals_gate.with(` alike — so a transaction is still seen after it
// moves. `MIN_SITES` below is the second half of the fix: a receiver-name
// heuristic can always be dodged by a rename the way the dot-prefix one was,
// so the count is also floored, and a drop below the floor fails the gate on
// its own rather than only printing a smaller number for a human to notice.
//
// One registry transaction in this crate reads the shims table on purpose,
// and it is worth knowing where before reading the limits below. `Cp`'s
// stale-connection rule has to compare a connection's registration time
// against the state it is about to overwrite, and comparing them anywhere but
// inside the transaction is check-then-act against the very lock that orders
// the race. It is written as an associated `promote_within(registry, shims,
// ...)` rather than a method, so the two tables it reaches are named in its
// signature where a reviewer sees them and a rename cannot widen them. This
// gate therefore reports zero, correctly: there is no `self` in that closure
// to drift through. Do not read the zero as "nothing reaches the shims".
//
// It is honestly limited three ways. First, textually: a capture hoisted
// under a different alias (`let d = self; ... registry.with(|r| d.shims...)`)
// evades it, because the threat it guards against is accidental drift, not
// a determined rewrite. Second, the masking pass is a hand-written
// approximation of Rust's lexical grammar, not `rustc`'s own tokenizer —
// it does not special-case every literal form (raw byte strings with
// unusual hash counts, exotic numeric-literal suffixes) and a construct
// that confuses it could in principle desync the mask the same way a bare
// lifetime once did. Two forms were found and fixed during review
// (a lifetime annotation, and a raw string with an unbalanced internal `"`
// count); both are covered by the probes this script's own test harness
// keeps in `tmp/gate-hardening-probe/`.
//
// Third, `CALL_RE`'s receiver is matched by *name*, not by type — it has no
// idea what a `registry`- or `gate`-named identifier actually is. That is
// deliberate (a textual check cannot resolve types), but it means a false
// match is possible in either direction. This crate already has a
// near-collision: `daemon/mod.rs`'s `stop_gates: Mutex<HashMap<String,
// Arc<Mutex<()>>>>` and its `stop_gate()` accessor produce local bindings
// literally named `gate` at several call sites — per-model stop-serialisation
// locks with nothing to do with `RegistryGate`. They do not match today only
// because every one of them calls `.lock(`, never `.with(`/`.try_with(`. If
// `stop_gate`'s lock — or any other `*gate*`-named type unrelated to
// `RegistryGate` — ever grew a `.with(`-shaped method, this script would
// silently *over-count* it as a registry transaction. That is the opposite
// failure from the blindness `CALL_RE` was broadened to fix, and it is worse
// in one specific way: an inflated count raises headroom above `MIN_SITES`,
// so a genuine loss of coverage elsewhere could be masked by a phantom site
// and the floor would never fire. Nothing here currently triggers it — this
// is a recorded risk, not a bug — but it is why `MIN_SITES` is a floor to
// investigate a drop against, not a number to trust blindly just because the
// gate is green.
//
// Multi-line receivers are handled, not merely assumed to be: `\s*` around
// the dot matches newlines, and this was confirmed against a real split
// receiver in this crate (`daemon/mod.rs`'s `self` / `.registry` / `.with(`
// spread across three lines) by running the pattern in isolation, not by
// reasoning about the regex alone.

import { readFileSync, readdirSync } from 'node:fs';
import { dirname, join, relative, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const repoRoot = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const srcRoot = join(repoRoot, 'crates', 'tunel-cp', 'src');

// Receiver is any identifier whose final segment contains `registry` or
// `gate` — not just `self.registry`/`cp.registry` — so a transaction reached
// through a bound parameter inside an owner module (`registry.with(...)` in
// `trace.rs`, or a future `approvals_gate.with(...)`) is still counted. See
// the file header for why the dot-prefixed original went blind to those.
const CALL_RE = /\b\w*(?:registry|gate)\w*\s*\.\s*(?:try_)?with\s*\(/gi;
const TOKEN_RE = /\b(?:self|cp)\b/g;

// A floor, not the exact expected count: this backstops `CALL_RE` itself
// being dodged by a rename the way `.registry.` was, by failing the gate the
// moment the number of transactions it can see drops, rather than only
// printing a smaller number for a human to notice or not. Raise this
// deliberately — never lower it to make a failing run pass — whenever a task
// is legitimately known to add registry transactions; a task that only moves
// existing ones leaves it where it is.
//
// Currently 140, verified by enumerating every match in the product tree and
// re-running this check after the dictation integration. The earlier floor of
// 36 predated the daemon decomposition and left enough unguarded headroom for
// more than a hundred sites to disappear without failing. This value includes
// the gate's deliberate Rust fixture sites because they are compiled call
// sites exercising the same closure scanner; JavaScript walkthrough fixtures
// add none and therefore cannot inflate it.
const MIN_SITES = 140;

// A char literal, matched from the opening `'`: either a single character
// that is not the quote, a backslash, or a newline, or a backslash escape
// (`\n`, `\t`, `\\`, `\0`, `\'`, `\"`, `\xNN`, `\u{...}`), then a closing
// `'`. A bare `'a` with no closing quote — a lifetime — does not match this,
// which is the point: matching it as a string opener is what let a lifetime
// silently swallow the rest of a closure body in an earlier version of this
// script.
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

// Single left-to-right pass that blanks every comment and every
// string/char literal, replacing each masked character with a space
// (newlines preserved), and leaves everything else — code, parens,
// identifiers including `self` and `cp` — untouched. The result is the
// same length as `src` with the same line structure, so an index or line
// number computed on it is also valid against the original text; that is
// what lets a later step report a violation's real file:line while only
// ever pattern-matching against the masked copy.
function maskSource(src) {
  const n = src.length;
  let out = '';
  let i = 0;
  while (i < n) {
    const c = src[i];
    const c2 = i + 1 < n ? src[i + 1] : '';
    const prevIsIdent = i > 0 ? isIdentChar(src[i - 1]) : false;

    // Line comment.
    if (c === '/' && c2 === '/') {
      while (i < n && src[i] !== '\n') {
        out += ' ';
        i++;
      }
      continue;
    }

    // Block comment, nestable (Rust's are).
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

    // Raw string, optionally byte-prefixed: r"...", r#"..."#, br##"..."##.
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

    // Regular string, optionally byte-prefixed: "...", b"...", with escapes.
    if (!prevIsIdent && (c === '"' || (c === 'b' && c2 === '"'))) {
      let k = i;
      if (c === 'b') {
        out += ' ';
        k++;
      }
      out += ' '; // opening quote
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

    // Char literal, optionally byte-prefixed: 'x', '\n', b'x' — only when
    // the text after the quote actually has that shape. Anything else
    // starting with `'` (a lifetime, `'static`, `'_`) is left as plain text.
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

// Walk from the call's opening paren to its matching close, tracking depth
// in the already-masked text — no live parens remain inside a comment or a
// string there, so a plain counter suffices.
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
