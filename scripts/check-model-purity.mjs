#!/usr/bin/env node

// `pwa/src/model/` is a pure state model: given the current state and an
// event, it returns the next state. It must not reach the DOM, the transport,
// storage, or the clock — not because impurity is inelegant, but because the
// whole point of extracting it from `app.ts` is that its behaviour can be
// asserted by calling a function with a value, with no daemon booted and no
// document mounted. A single `Date.now()` or `document.querySelector` inside
// it makes a test either non-deterministic or dependent on a browser, and the
// module quietly stops being the thing it was extracted to be.
//
// TypeScript cannot express that constraint. `noImplicitAny` and friends have
// nothing to say about which globals a module touches, and `import type` is
// erased at compile time rather than enforced as a boundary. So this is a
// textual gate, run at every `make check`: mask every comment, string,
// template literal and regex literal in each file under the scan root, then
// apply two rules to what is left.
//
//   1. An import whitelist. Every static specifier, every side-effect import
//      and every dynamic `import(...)` must resolve inside the model tree, or
//      be one of the value-import entries in `ALLOWED_ALWAYS` (pure data,
//      pure types, pure arithmetic), or be `../conn.js` / `../views/types.js`
//      reached by an `import type` in full. A mixed `import { type A, B }` is
//      a violation: it emits a real runtime import of a module that owns a
//      WebSocket. The rule is a whitelist and not a denylist on purpose —
//      `../store.js` looks innocent from here, and the IndexedDB it reaches
//      lives in a file this checker never opens.
//
//      The `ALLOWED_ALWAYS` entries are not merely trusted on that
//      description. What Rule 1 grants them is a value import, which means
//      the model tree can call into them, which means their own purity is
//      exactly as load-bearing as the model tree's — so the source files
//      those specifiers resolve to (found by trying `.ts`/`.tsx`/`.mts`
//      next to the resolved path) are scanned by both rules below, the same
//      as every file under the scan root. A pure module living outside the
//      model tree is therefore admitted by measurement, not by where it
//      happens to sit in the directory listing. `../conn.js` and `../views/types.js`
//      are not: they are reachable only through `import type`, which erases
//      at compile time and reaches nothing at runtime, so there is nothing
//      for a value-import or global-reference rule to find there.
//
//   2. A global-reference scan, for the impure globals this app actually
//      touches. Reported only when the identifier is neither a member access
//      (`entry.location` is a property, not the global) nor a name the file
//      itself declares.
//
// Deliberately not ported from `scripts/check-registry-closures.mjs`: its
// masker. That one is for Rust, where a string cannot contain code. A
// TypeScript template literal can — `` `${`${x}`}` `` nests backticks inside
// `${}` inside a backtick — and a masker that loses track of that desyncs and
// blanks the rest of the file, at which point the gate reports clean on source
// that plainly violates. The masker below tracks template nesting with a
// recursive scan rather than a flat "find the next backtick", and it
// distinguishes a regex literal from a division by the preceding token.
//
// Known limits, stated rather than discovered later:
//
// - `Date` in a *type* position (`readonly at: Date`) is reported. That is a
//   false positive textually and arguably not one in substance: a pure state
//   model should carry epoch numbers, not live objects. If a legitimate need
//   appears, this is where to fix it.
// - Parameter collection is a heuristic over arrow functions, `function`
//   declarations, `catch` bindings and `const`/`let`/`var` declarators. A
//   parameter it fails to see, named after a global, is reported as a
//   violation — loud, not silent.
// - Declared names are collected per *file*, not per scope. One parameter
//   named `document` anywhere in a file therefore silences every `document`
//   in it. That is the one failure direction here that is quiet, and it is
//   the price of not writing a scope resolver; shadowing a global's name in
//   a module whose whole purpose is not to touch that global is the sort of
//   thing review should catch anyway.
// - A specifier assembled at runtime (`import(someVar)`) is reported as a
//   violation, because a whitelist that cannot read the specifier cannot
//   approve it.

import { existsSync, readFileSync, readdirSync, statSync } from 'node:fs';
import { dirname, isAbsolute, join, relative, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const repoRoot = resolve(dirname(fileURLToPath(import.meta.url)), '..');

// Optional first argument overrides the scan root; the fixtures use it to
// point the same checker at a directory that is not the real model tree.
const scanRoot = process.argv[2]
  ? resolve(process.cwd(), process.argv[2])
  : join(repoRoot, 'pwa', 'src', 'model');

// Allowed as a value import without being inside the model tree — but not
// unconditionally: the driver below scans the source each of these resolves
// to with the same two rules as everything under the scan root, so "pure
// data and pure types with no runtime reach" is measured here, not merely
// asserted the way granting the specifier alone would be.
// `../views/reader-span.js` and the limits it reads are here for a reason
// worth stating: the run of file windows the reader holds has rules — what
// abuts what, which edge has run out, what a jump throws away — and both the
// state model and the view that draws it apply the same ones. Two
// implementations of that is two things to keep in step, and the one that
// drifts is silent. They sit beside the reader because the reader is what
// applies them on every scroll; they touch no DOM, and this checker measures
// that rather than taking it on trust, by scanning them exactly as it scans
// the model tree.
const ALLOWED_ALWAYS = [
  '../frame-body.js', '../state.js', '../views/reader-span.js', '../views/reader-limits.js',
];
// Allowed only through `import type …` in full — importing these for value
// pulls in a module that owns a connection, a renderer, or a live codec.
//
// `../wire.js` is on this list rather than `ALLOWED_ALWAYS` because it is two
// things in one file: the shapes that travel on the link, which are erased at
// compile time and cost a model file nothing, and the encoder that puts them
// there, which constructs a `TextEncoder` at module scope. A model slice that
// names a wire shape is describing what arrived; one that imported the codec
// for value would be doing the connection's job.
const ALLOWED_TYPE_ONLY = ['../views/types.js', '../conn.js', '../wire.js'];

const allowedAlwaysPaths = new Set(ALLOWED_ALWAYS.map((s) => resolve(scanRoot, s)));
const allowedTypeOnlyPaths = new Set(ALLOWED_TYPE_ONLY.map((s) => resolve(scanRoot, s)));

// Impure globals. `Math.random` is written dotted because the bare `Math` is
// pure; every other entry is a whole identifier.
//
// `globalThis` heads the list because without it the rest of the list is
// optional. `isMemberAccess` declines to report anything preceded by a dot —
// correctly, since `entry.location` is a property — so in
// `globalThis.fetch(...)` the `fetch` is suppressed as a member access and, if
// `globalThis` itself were unwatched, nothing at all would be reported. Every
// global below is reachable that way, so a model file could hold the DOM and
// the network through `globalThis.*` alone and this gate would print clean.
// Found by review, not by the fixtures; `fail-global-this/` now pins it.
//
// `self`, `top`, `parent` and `frames` are the same defect, not four more
// tokens: each is a holder object that reaches every global above it while the
// member-access rule suppresses whatever is read through it. `self` is the one
// that matters most here — it is the standard global alias inside a service
// worker, and this repository's own `pwa/src/sw.ts` is written against it, so
// it is the alias a model module is most likely to acquire by copy-paste.
//
// `frames` is deliberately included despite being a common identifier in this
// codebase (`SessionState.frames`, `TraceCache.frames(channel)`). Those are
// member accesses and are suppressed by the dot rule; a `frames` bound by a
// parameter or a declarator — including every destructuring form, which was
// probed rather than assumed before this token was added — is suppressed as a
// declared local. `pass-destructured-frames/` pins that, so a later change to
// the locals collection cannot quietly turn this token into a false positive
// across the trace modules and get the gate interpreted out of the way.
const GLOBAL_TOKENS = [
  'globalThis',
  'self',
  'top',
  'parent',
  'frames',
  'document',
  'window',
  'navigator',
  'location',
  'fetch',
  'console',
  'WebSocket',
  'indexedDB',
  'atob',
  'setTimeout',
  'setInterval',
  'queueMicrotask',
  'crypto',
  'performance',
  'Date',
];
const DOTTED_GLOBAL_TOKENS = ['Math.random'];

// ---------------------------------------------------------------------------
// Masking
// ---------------------------------------------------------------------------

// A `/` right after one of these starts a regex literal, not a division.
// After anything that produces a value — an identifier, a number, `)`, `]` —
// it is a division.
const REGEX_PRECEDING_KEYWORDS = new Set([
  'return',
  'typeof',
  'instanceof',
  'in',
  'of',
  'new',
  'delete',
  'void',
  'yield',
  'await',
  'case',
  'do',
  'else',
  'throw',
  'if',
  'while',
  'for',
  'switch',
  'extends',
]);

// Blanks every comment, string, template-literal text and regex literal,
// replacing each masked character with a space and preserving newlines, so the
// result has the same length and line structure as the input. An index or a
// line number computed on the masked copy is therefore valid against the
// original — that is what lets a violation be reported at its real `path:line`
// while every pattern only ever runs against masked text.
//
// The *expressions* inside a template's `${…}` are deliberately left
// unmasked: they are code, and `` `${Date.now()}` `` is exactly the kind of
// impurity this gate exists to catch. Only the literal text around them, the
// backticks and the `${`/`}` delimiters are blanked.
function maskSource(src) {
  const n = src.length;
  const out = src.split('');
  const blank = (a, b) => {
    for (let k = a; k < b && k < n; k++) out[k] = src[k] === '\n' ? '\n' : ' ';
  };

  function maskQuoted(i) {
    const quote = src[i];
    let k = i + 1;
    while (k < n) {
      const c = src[k];
      if (c === '\\') {
        k += 2;
        continue;
      }
      if (c === quote) {
        k++;
        break;
      }
      if (c === '\n') break; // unterminated; stop at the line end
      k++;
    }
    blank(i, k);
    return k;
  }

  // Returns `i` unchanged when what follows is not actually a regex literal,
  // so the caller can fall through and treat the `/` as an operator.
  function maskRegex(i) {
    let k = i + 1;
    let inClass = false;
    let closed = false;
    while (k < n) {
      const c = src[k];
      if (c === '\\') {
        k += 2;
        continue;
      }
      if (c === '\n') return i;
      if (inClass) {
        if (c === ']') inClass = false;
      } else if (c === '[') {
        inClass = true;
      } else if (c === '/') {
        k++;
        closed = true;
        break;
      }
      k++;
    }
    if (!closed) return i;
    while (k < n && /[a-z]/.test(src[k])) k++; // flags
    blank(i, k);
    return k;
  }

  function maskTemplate(i) {
    blank(i, i + 1); // opening backtick
    let k = i + 1;
    while (k < n) {
      const c = src[k];
      if (c === '\\') {
        blank(k, k + 2);
        k += 2;
        continue;
      }
      if (c === '`') {
        blank(k, k + 1);
        return k + 1;
      }
      if (c === '$' && src[k + 1] === '{') {
        blank(k, k + 2);
        // Scan the substitution as code — nested templates, strings, comments
        // and object literals inside it are handled by the same machinery, so
        // a `}` belonging to an object literal or an inner template does not
        // end the substitution.
        const end = scanCode(k + 2, true);
        if (end >= n) return n;
        blank(end, end + 1); // the `}` closing the substitution
        k = end + 1;
        continue;
      }
      blank(k, k + 1);
      k++;
    }
    return k;
  }

  // Walks code. With `stopAtCloseBrace`, returns the index of the `}` that
  // closes the enclosing template substitution (depth 0), without consuming it.
  function scanCode(start, stopAtCloseBrace) {
    let i = start;
    let depth = 0;
    let prev = 'punct';
    while (i < n) {
      const c = src[i];
      const c2 = src[i + 1];

      if (c === '/' && c2 === '/') {
        let end = src.indexOf('\n', i);
        if (end === -1) end = n;
        blank(i, end);
        i = end;
        continue;
      }
      if (c === '/' && c2 === '*') {
        let end = src.indexOf('*/', i + 2);
        end = end === -1 ? n : end + 2;
        blank(i, end);
        i = end;
        continue;
      }
      if (c === '"' || c === "'") {
        i = maskQuoted(i);
        prev = 'value';
        continue;
      }
      if (c === '`') {
        i = maskTemplate(i);
        prev = 'value';
        continue;
      }
      if (c === '/' && prev !== 'value') {
        const end = maskRegex(i);
        if (end > i) {
          i = end;
          prev = 'value';
          continue;
        }
      }
      if (c === '{') {
        depth++;
        i++;
        prev = 'punct';
        continue;
      }
      if (c === '}') {
        if (stopAtCloseBrace && depth === 0) return i;
        depth--;
        i++;
        prev = 'punct';
        continue;
      }
      if (/[A-Za-z_$]/.test(c)) {
        let k = i;
        while (k < n && /[A-Za-z0-9_$]/.test(src[k])) k++;
        prev = REGEX_PRECEDING_KEYWORDS.has(src.slice(i, k)) ? 'punct' : 'value';
        i = k;
        continue;
      }
      if (/[0-9]/.test(c)) {
        let k = i;
        while (k < n && /[0-9a-zA-Z_.]/.test(src[k])) k++;
        prev = 'value';
        i = k;
        continue;
      }
      if (c === ')' || c === ']') {
        prev = 'value';
        i++;
        continue;
      }
      if (/\s/.test(c)) {
        i++; // whitespace does not change the preceding significant token
        continue;
      }
      prev = 'punct';
      i++;
    }
    return i;
  }

  scanCode(0, false);
  return out.join('');
}

// ---------------------------------------------------------------------------
// Declared locals
// ---------------------------------------------------------------------------

const IDENT_RE = /[A-Za-z_$][A-Za-z0-9_$]*/g;

// Keywords whose `keyword (…) { … }` shape is identical to a method
// declaration. Binding their parenthesised contents would be actively harmful:
// `if (document) { … }` would register `document` as a declared local and
// suppress every reference to it in the file.
const NOT_A_METHOD_NAME = new Set([
  'if',
  'else',
  'for',
  'while',
  'do',
  'switch',
  'case',
  'default',
  'try',
  'catch',
  'finally',
  'with',
  'return',
  'throw',
  'typeof',
  'instanceof',
  'new',
  'delete',
  'void',
  'await',
  'yield',
  'in',
  'of',
  'function',
  'class',
  'const',
  'let',
  'var',
  'import',
  'export',
  'type',
  'interface',
  'enum',
  'namespace',
  'declare',
]);

// Index of the bracket closing the one at `open`, counting depth across all
// three bracket kinds. Only ever called on masked text, where no bracket
// inside a string or a comment survives to be counted.
function matchingClose(text, open) {
  let depth = 0;
  for (let i = open; i < text.length; i++) {
    const c = text[i];
    if (c === '(' || c === '[' || c === '{') depth++;
    else if (c === ')' || c === ']' || c === '}') {
      depth--;
      if (depth === 0) return i;
    }
  }
  return text.length;
}

function matchingOpenBackwards(text, close) {
  let depth = 0;
  for (let i = close; i >= 0; i--) {
    const c = text[i];
    if (c === ')' || c === ']' || c === '}') depth++;
    else if (c === '(' || c === '[' || c === '{') {
      depth--;
      if (depth === 0) return i;
    }
  }
  return -1;
}

// Every identifier in a destructuring pattern is taken as bound. That
// over-collects (`const { a: b } = x` yields both `a` and `b`), which can only
// suppress a report, never invent one — and a file that destructures a name
// like `location` out of something has to have got that something from an
// import or a global this gate already sees.
function addPatternNames(text, names) {
  for (const m of text.matchAll(IDENT_RE)) names.add(m[0]);
}

function addParamNames(paramText, names) {
  let depth = 0;
  let start = 0;
  const parts = [];
  for (let i = 0; i < paramText.length; i++) {
    const c = paramText[i];
    if (c === '(' || c === '[' || c === '{' || c === '<') depth++;
    else if (c === ')' || c === ']' || c === '}' || c === '>') depth--;
    else if (c === ',' && depth === 0) {
      parts.push(paramText.slice(start, i));
      start = i + 1;
    }
  }
  parts.push(paramText.slice(start));

  for (let part of parts) {
    part = part.trim().replace(/^\.\.\./, '').trim();
    // Strip modifiers a parameter property may carry.
    part = part.replace(/^(?:public|private|protected|readonly)\s+/g, '').trim();
    if (part === '') continue;
    if (part[0] === '{' || part[0] === '[') {
      addPatternNames(part.slice(0, matchingClose(part, 0) + 1), names);
      continue;
    }
    const m = /^[A-Za-z_$][A-Za-z0-9_$]*/.exec(part);
    if (m) names.add(m[0]);
  }
}

// Names the file itself binds: declarators, parameters, catch bindings and
// import bindings. Anything in here is not the global of the same name.
function declaredLocals(masked) {
  const names = new Set();

  // `const` / `let` / `var`, including destructuring and comma-separated
  // declarators. The walk skips type annotations and initialisers by moving to
  // the next top-level `,` or the terminating `;`/`)`.
  const declRe = /\b(?:const|let|var)\s+/g;
  let m;
  while ((m = declRe.exec(masked)) !== null) {
    let i = m.index + m[0].length;
    for (;;) {
      while (i < masked.length && /\s/.test(masked[i])) i++;
      if (i >= masked.length) break;
      if (masked[i] === '{' || masked[i] === '[') {
        const close = matchingClose(masked, i);
        addPatternNames(masked.slice(i, close + 1), names);
        i = close + 1;
      } else {
        const id = /^[A-Za-z_$][A-Za-z0-9_$]*/.exec(masked.slice(i));
        if (!id) break;
        names.add(id[0]);
        i += id[0].length;
      }
      // Advance to the next top-level `,` (another declarator) or stop.
      let depth = 0;
      let sawComma = false;
      while (i < masked.length) {
        const c = masked[i];
        if (c === '(' || c === '[' || c === '{') depth++;
        else if (c === ')' || c === ']' || c === '}') {
          if (depth === 0) break;
          depth--;
        } else if (depth === 0 && c === ';') break;
        else if (depth === 0 && c === ',') {
          sawComma = true;
          i++;
          break;
        }
        i++;
      }
      if (!sawComma) break;
    }
  }

  // `function name(params)` and `function* name(params)`.
  const fnRe = /\bfunction\s*\*?\s*[A-Za-z0-9_$]*\s*(?:<[^>]*>)?\s*\(/g;
  while ((m = fnRe.exec(masked)) !== null) {
    const open = m.index + m[0].length - 1;
    const close = matchingClose(masked, open);
    addParamNames(masked.slice(open + 1, close), names);
  }

  // Method *parameters*: `advanceGap(channel: string, frames: Frame[]): void {`
  // binds `frames`, and a body that then reads `frames` is reading the
  // parameter, not the global. `function` declarations and arrows are covered
  // above; this is the method form.
  //
  // The method *name* is deliberately **not** bound. Binding it suppressed the
  // name file-wide, so a method named after a watched global hid every genuine
  // reference to that global in the same file:
  //
  //     export class Bad {
  //       fetch(url: string): Promise<Response> { return fetch(url); }
  //     }
  //
  // reported clean. The earlier justification for binding it was
  // `TraceCache.frames(channel)` in `pwa/src/cache.ts` — but this gate's scan
  // root is `pwa/src/model/`, and `cache.ts` is a file it never opens. That was
  // a symptom visible only through a whole-tree diagnostic run, never a real
  // false positive, and it was not worth buying with a file-wide suppression.
  // Model modules are plain exported functions — no classes, no `this` — so a
  // method named `frames` inside `model/` is not a case to protect; if one ever
  // appears it now fails loud, which is the right direction for this gate.
  //
  // A method is distinguished from a plain call by what follows the closing
  // paren: a `{`, optionally behind a `: ReturnType`. Control-flow keywords are
  // excluded, because `if (document) {` has the same shape and binding its
  // contents would silently suppress a real violation.
  const methodRe =
    /(?:^|[\n{;}])[ \t]*(?:(?:public|private|protected|readonly|static|async|get|set|override|abstract)\s+)*([A-Za-z_$][A-Za-z0-9_$]*)\s*(?:<[^>()]*>)?\s*\(/g;
  while ((m = methodRe.exec(masked)) !== null) {
    if (NOT_A_METHOD_NAME.has(m[1])) continue;
    const open = m.index + m[0].length - 1;
    const close = matchingClose(masked, open);
    let k = close + 1;
    while (k < masked.length && /\s/.test(masked[k])) k++;
    if (masked[k] === ':') {
      // Skip a return-type annotation, but only as far as the next `{`; if a
      // `;` or `=` comes first this was not a method body.
      while (k < masked.length && masked[k] !== '{' && masked[k] !== ';' && masked[k] !== '=') k++;
    }
    if (masked[k] !== '{') continue;
    addParamNames(masked.slice(open + 1, close), names);
    methodRe.lastIndex = open + 1;
  }

  // `catch (e)`.
  const catchRe = /\bcatch\s*\(/g;
  while ((m = catchRe.exec(masked)) !== null) {
    const open = m.index + m[0].length - 1;
    const close = matchingClose(masked, open);
    addParamNames(masked.slice(open + 1, close), names);
  }

  // Arrow functions, found from the `=>` backwards: `(a, b) =>`,
  // `(a: X): Y =>`, and the parenthesis-free `x =>`.
  for (let i = 0; i + 1 < masked.length; i++) {
    if (masked[i] !== '=' || masked[i + 1] !== '>') continue;
    let j = i - 1;
    while (j >= 0 && /\s/.test(masked[j])) j--;
    if (j < 0) continue;
    if (/[A-Za-z0-9_$]/.test(masked[j])) {
      let k = j;
      while (k >= 0 && /[A-Za-z0-9_$]/.test(masked[k])) k--;
      const word = masked.slice(k + 1, j + 1);
      let p = k;
      while (p >= 0 && /\s/.test(masked[p])) p--;
      if (p >= 0 && masked[p] === ':') {
        // A return-type annotation: the parameter list is the `)` before it.
        let q = p;
        while (q >= 0 && masked[q] !== ')') q--;
        if (q >= 0) {
          const open = matchingOpenBackwards(masked, q);
          if (open >= 0) addParamNames(masked.slice(open + 1, q), names);
        }
      } else {
        names.add(word); // single unparenthesised parameter
      }
      continue;
    }
    if (masked[j] === ')') {
      const open = matchingOpenBackwards(masked, j);
      if (open >= 0) addParamNames(masked.slice(open + 1, j), names);
    }
  }

  // Import bindings: a locally bound name is not the global of that name.
  const importRe = /\bimport\b(?!\s*\()([^;=]*?)\bfrom\b/g;
  while ((m = importRe.exec(masked)) !== null) {
    addPatternNames(m[1].replace(/\btype\b/g, ' '), names);
  }

  return names;
}

// ---------------------------------------------------------------------------
// Rule 2 — the import whitelist
// ---------------------------------------------------------------------------

function insideScanRoot(p) {
  const rel = relative(scanRoot, p);
  return rel !== '' && !rel.startsWith('..') && !isAbsolute(rel);
}

function specifierAllowed(file, spec, typeOnly) {
  if (!spec.startsWith('.')) return false; // bare package or node builtin
  const resolved = resolve(dirname(file), spec);
  if (insideScanRoot(resolved)) return true;
  if (ALLOWED_ALWAYS.includes(spec) || allowedAlwaysPaths.has(resolved)) return true;
  if (ALLOWED_TYPE_ONLY.includes(spec) || allowedTypeOnlyPaths.has(resolved)) return typeOnly;
  return false;
}

// A match found in the original text is real code only if the same keyword
// survives in the masked copy at the same index — otherwise it sits inside a
// comment or a string.
function isLiveAt(masked, index, keyword) {
  return masked.startsWith(keyword, index);
}

function checkImports(file, src, masked, report) {
  // `import … from '…'` / `export … from '…'`. The middle is bounded by `;`
  // and `=` so a preceding statement without a specifier cannot run on into
  // the next statement's `from`.
  const staticRe = /\b(import|export)\b(?!\s*\()([^;=]*?)\bfrom\s*(['"])([^'"\n]*)\3/g;
  let m;
  while ((m = staticRe.exec(src)) !== null) {
    if (!isLiveAt(masked, m.index, m[1])) continue;
    const typeOnly = /^\s*type\b/.test(m[2]);
    if (!specifierAllowed(file, m[4], typeOnly)) {
      report(
        m.index,
        'import-whitelist',
        typeOnly
          ? `\`${m[4]}\` is not on the import whitelist`
          : `\`${m[4]}\` is not on the import whitelist for a value import`,
      );
    }
  }

  // Side-effect import: `import './x.js';`.
  const bareRe = /\bimport\s*(['"])([^'"\n]*)\1/g;
  while ((m = bareRe.exec(src)) !== null) {
    if (!isLiveAt(masked, m.index, 'import')) continue;
    if (!specifierAllowed(file, m[2], false)) {
      report(m.index, 'import-whitelist', `side-effect import of \`${m[2]}\` is not on the whitelist`);
    }
  }

  // Dynamic `import(...)`. Never type-only — it is a runtime load by
  // definition — so the type-only entries are not available to it.
  const dynRe = /\bimport\s*\(/g;
  while ((m = dynRe.exec(src)) !== null) {
    if (!isLiveAt(masked, m.index, 'import')) continue;
    const open = m.index + m[0].length - 1;
    // Bracket-match on the masked copy so a `)` inside the specifier string
    // cannot end the call early, then read the specifier from the original.
    const close = matchingClose(masked, open);
    const arg = src.slice(open + 1, close).trim();
    const lit = /^(['"])([^'"]*)\1$/.exec(arg);
    if (!lit) {
      report(m.index, 'import-whitelist', 'dynamic import of a non-literal specifier');
      continue;
    }
    if (!specifierAllowed(file, lit[2], false)) {
      report(m.index, 'import-whitelist', `dynamic import of \`${lit[2]}\` is not on the whitelist`);
    }
  }
}

// ---------------------------------------------------------------------------
// Rule 3 — the global-reference scan
// ---------------------------------------------------------------------------

// True when the identifier at `idx` is the property half of a member access:
// `entry.location`, `entry?.location`. A spread (`...location`) is a real
// reference and is not excluded here.
function isMemberAccess(masked, idx) {
  let j = idx - 1;
  while (j >= 0 && /\s/.test(masked[j])) j--;
  if (j < 0 || masked[j] !== '.') return false;
  return !(j - 1 >= 0 && masked[j - 1] === '.');
}

// Modifiers a declaration may carry between the opener and the member name;
// `readonly location: string` is still a property key.
const MEMBER_MODIFIERS = new Set([
  'readonly',
  'public',
  'private',
  'protected',
  'static',
  'declare',
  'abstract',
  'get',
  'set',
  'async',
]);

// True when the identifier is a key in an object literal, an object type, or
// an interface body — `{ location: string }`, or a member on its own line.
// Requires both the trailing `:`/`?:` and a preceding `{`, `,`, `;` or line
// break, so a ternary's `flag ? Date : other` is not swallowed by this.
function isPropertyKey(masked, start, end) {
  let k = end;
  while (k < masked.length && /[ \t]/.test(masked[k])) k++;
  if (masked[k] === '?') {
    k++;
    while (k < masked.length && /[ \t]/.test(masked[k])) k++;
  }
  if (masked[k] !== ':') return false;

  let j = start - 1;
  for (let hop = 0; hop < MEMBER_MODIFIERS.size; hop++) {
    while (j >= 0 && /[ \t]/.test(masked[j])) j--;
    if (j < 0) return true;
    if (!/[A-Za-z0-9_$]/.test(masked[j])) break;
    let w = j;
    while (w >= 0 && /[A-Za-z0-9_$]/.test(masked[w])) w--;
    if (!MEMBER_MODIFIERS.has(masked.slice(w + 1, j + 1))) return false;
    j = w;
  }
  while (j >= 0 && /[ \t]/.test(masked[j])) j--;
  if (j < 0) return true;
  const p = masked[j];
  return p === '{' || p === ',' || p === ';' || p === '\n';
}

function checkGlobals(file, src, masked, report) {
  const locals = declaredLocals(masked);

  const plainRe = new RegExp(`\\b(?:${GLOBAL_TOKENS.join('|')})\\b`, 'g');
  let m;
  while ((m = plainRe.exec(masked)) !== null) {
    const name = m[0];
    if (locals.has(name)) continue;
    if (isMemberAccess(masked, m.index)) continue;
    if (isPropertyKey(masked, m.index, m.index + name.length)) continue;
    report(m.index, 'global-reference', `\`${name}\` is a global this module may not reach`);
  }

  for (const dotted of DOTTED_GLOBAL_TOKENS) {
    const [head, tail] = dotted.split('.');
    const re = new RegExp(`\\b${head}\\s*\\.\\s*${tail}\\b`, 'g');
    let d;
    while ((d = re.exec(masked)) !== null) {
      if (locals.has(head)) continue;
      if (isMemberAccess(masked, d.index)) continue;
      report(d.index, 'global-reference', `\`${dotted}\` is a global this module may not reach`);
    }
  }
}

// ---------------------------------------------------------------------------
// Driver
// ---------------------------------------------------------------------------

function listTsFiles(dir) {
  const out = [];
  for (const entry of readdirSync(dir, { withFileTypes: true }).sort((a, b) =>
    a.name.localeCompare(b.name),
  )) {
    if (entry.name === 'node_modules' || entry.name.startsWith('.')) continue;
    const full = join(dir, entry.name);
    if (entry.isDirectory()) out.push(...listTsFiles(full));
    else if (entry.isFile() && /\.(ts|tsx|mts)$/.test(entry.name)) out.push(full);
  }
  return out;
}

function lineAt(src, index) {
  let line = 1;
  for (let i = 0; i < index; i++) if (src[i] === '\n') line++;
  return line;
}

const displayRoot = relative(process.cwd(), scanRoot) || '.';

// `pwa/src/model/` does not exist until the modules are extracted into it, and
// the gate runs from the first commit onwards. An absent root is nothing to
// check, not a crash.
if (!existsSync(scanRoot) || !statSync(scanRoot).isDirectory()) {
  console.log(`${displayRoot} does not exist; nothing to check`);
  process.exit(0);
}

// `allowedAlwaysPaths` holds each `ALLOWED_ALWAYS` specifier resolved as an
// *import target* — `.js`, TypeScript convention for an ESM-style specifier
// the compiler rewrites to `.ts` at resolution time. The file that specifier
// actually names on disk is the sibling with a TS extension, found here
// rather than assumed, so a specifier that stops resolving to a real file is
// a loud failure below rather than a silently-skipped scan.
//
// Only attempted against the *real* model tree (no `argv[2]` override). The
// purity fixtures point this checker at
// a lone `a.ts` to probe one rule in isolation; they were never meant to have
// a `frame-body.ts` next to them, and a fixture is not where this checker's
// own dependency-purity coverage is proven — the mutation drill in the round
// that added this (see the ledger) is.
function sourceFileFor(jsResolvedPath) {
  for (const ext of ['.ts', '.tsx', '.mts']) {
    const candidate = jsResolvedPath.replace(/\.m?js$/, ext);
    if (existsSync(candidate) && statSync(candidate).isFile()) return candidate;
  }
  return null;
}

const dependencyFiles = [];
if (!process.argv[2]) {
  for (const jsPath of allowedAlwaysPaths) {
    const src = sourceFileFor(jsPath);
    if (!src) {
      console.log(`${relative(process.cwd(), jsPath)}: no source file found for an ALLOWED_ALWAYS entry`);
      process.exit(1);
    }
    dependencyFiles.push(src);
  }
}

const files = [...listTsFiles(scanRoot), ...dependencyFiles];
const violations = [];

// Every rule below matches against the masked copy and reports the line it
// found in the original. That is only sound while the two are the same length
// with newlines in the same places. A masker that desyncs does not report a
// wrong line, it blanks the rest of the file and reports *clean* — the exact
// failure that makes a textual gate worse than no gate. So the invariant is
// asserted per file rather than reasoned about.
function assertMaskAligned(src, masked, shown) {
  let bad = masked.length !== src.length;
  if (!bad) {
    for (let i = 0; i < src.length; i++) {
      if ((src[i] === '\n') !== (masked[i] === '\n')) {
        bad = true;
        break;
      }
    }
  }
  if (bad) {
    console.log(
      `${shown}: the mask desynchronised from the source (length or newline ` +
        'positions differ). Every line number this gate reports comes from ' +
        'that alignment, and a desynced mask silently blanks code rather than ' +
        'checking it — so this is a failure, not a warning.',
    );
    process.exit(1);
  }
}

for (const file of files) {
  const src = readFileSync(file, 'utf8');
  const masked = maskSource(src);
  const shown = relative(process.cwd(), file);
  assertMaskAligned(src, masked, shown);
  const report = (index, rule, detail) => {
    violations.push({ file: shown, line: lineAt(src, index), rule, detail });
  };
  checkImports(file, src, masked, report);
  checkGlobals(file, src, masked, report);
}

violations.sort((a, b) => a.file.localeCompare(b.file) || a.line - b.line || a.rule.localeCompare(b.rule));

console.log(
  `${files.length} file(s): ${files.length - dependencyFiles.length} under ${displayRoot}, ` +
    `${dependencyFiles.length} ALLOWED_ALWAYS dependency file(s) (${dependencyFiles
      .map((f) => relative(process.cwd(), f))
      .join(', ')})`,
);

if (violations.length > 0) {
  console.log(`${violations.length} model-purity violation(s):`);
  for (const v of violations) {
    console.log(`  ${v.file}:${v.line}: ${v.rule}: ${v.detail}`);
  }
  process.exit(1);
}

console.log('no impure imports and no impure global references');
process.exit(0);
