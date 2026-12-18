#!/usr/bin/env node

// The pure state model in `pwa/src/model/` maps a state and event to the next
// state. DOM, transport, storage and clock access would make its function-only
// tests depend on a browser, daemon or nondeterministic input.
//
// TypeScript's type checks do not restrict global access or require imports
// to be type-only. This textual gate masks comments and literal text, then
// checks imports and global references in the remaining code.
//
//   1. Import whitelist: static, side-effect and dynamic imports must resolve
//      inside the model tree or to an allowed entry. The `ALLOWED_ALWAYS`
//      entries permit value imports of pure data, types and arithmetic.
//      The `ALLOWED_TYPE_ONLY` entries require a whole `import type` statement.
//      A mixed `import { type A, B }` emits a runtime import and is refused
//      for those entries. Importing `../connection/conn.js` for value loads connection
//      code and its storage and codec dependencies into the model.
//      A whitelist prevents indirect effects through
//      unscanned dependencies, such as IndexedDB access via `../store.js`.
//
//      Scan the `.ts`/`.tsx`/`.mts` source of every `ALLOWED_ALWAYS` dependency
//      with both rules too: the model can execute those modules at runtime.
//      Type-only dependencies need no scan because their imports are erased.
//
//   2. Global-reference scan: report impure global identifiers unless they are
//      member accesses (`entry.location`) or names declared in the file.
//
// The Rust masker in `scripts/check-registry-closures.mjs` cannot parse code
// inside TypeScript templates. Nested backticks in `` `${`${x}`}` `` require
// recursive scanning. Searching for the next backtick can instead mask the
// rest of the file and miss violations. The preceding token distinguishes
// regex literals from division.
//
// Known limits:
//
// - The scan reports `Date` in type positions (`readonly at: Date`) too.
//   Model state should store epoch numbers. A legitimate need for Date types
//   would require refining this rule.
// - Binding collection is heuristic. A missed parameter named after a global
//   produces a false positive.
// - Declared names are collected per file, not per scope. A parameter named
//   `document` suppresses all references to that name in the file, including
//   actual global references. Of these binding-collection failures, only
//   over-collection silently suppresses violations. This tradeoff avoids a
//   scope resolver, so review must check global-name shadowing.
// - Runtime-built specifiers (`import(someVar)`) are refused because the
//   whitelist cannot resolve their targets.

import { existsSync, readFileSync, readdirSync, statSync } from 'node:fs';
import { dirname, isAbsolute, join, relative, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const repoRoot = resolve(dirname(fileURLToPath(import.meta.url)), '..');

// Fixtures override the scan root to test this checker outside the model tree.
const scanRoot = process.argv[2]
  ? resolve(process.cwd(), process.argv[2])
  : join(repoRoot, 'pwa', 'src', 'model');

// Value-import exceptions outside the model tree must pass the same scans.
// The reader span and limits modules share window-adjacency, exhausted-edge
// and jump-discard rules between model and view, avoiding divergent copies.
// They live beside the reader that applies them on scroll, but must stay
// independent of the DOM.
const ALLOWED_ALWAYS = [
  '../frame-body.js', '../views/reader-span.js', '../views/reader-limits.js',
];
// Require whole `import type` statements to avoid loading connection,
// renderer or codec code at runtime. In particular, `../wire.js` exports wire
// types alongside a codec that constructs a module-scope `TextEncoder`.
// Model modules may describe received data without loading that codec.
// The diagnostics schema declares the recorder's closed word lists once; the
// model names its decisions with them without loading the recorder.
const ALLOWED_TYPE_ONLY = ['../views/types.js', '../connection/conn.js', '../wire.js', '../diagnostics/schema.js'];

const allowedAlwaysPaths = new Set(ALLOWED_ALWAYS.map((s) => resolve(scanRoot, s)));
const allowedTypeOnlyPaths = new Set(ALLOWED_TYPE_ONLY.map((s) => resolve(scanRoot, s)));

// Check `Math.random` as a dotted name because other Math operations are pure.
// Check global objects too: the member-access exemption suppresses `fetch` in
// `globalThis.fetch(...)`, so ignoring `globalThis` would permit network and
// DOM access. The `fail-global-this/` fixture checks that failure.
// The aliases `self`, `top`, `parent` and `frames` permit the same bypass.
// Service-worker code in `pwa/src/sw.ts` uses `self`, making copied code a
// plausible source of that alias in model modules.
// Keep `frames` despite its common use as a local name. Member accesses such
// as `SessionState.frames` and `TraceCache.frames(channel)` are exempt, as are
// parameter and variable bindings, including destructuring. Probes of the
// destructuring forms reported no violations before this entry was added.
// The fixture `pass-destructured-frames/` fails if binding collection starts
// reporting those bindings, which could lead maintainers to disable the rule.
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

// Treat `/` after these keywords as a regex opener. Treat it after a value
// token (an identifier, number, `)` or `]`) as division.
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

// Preserve length and newline positions while masking comments and literals,
// so violation offsets still identify the original source lines. Leave code
// inside template substitutions unmasked to catch effects in expressions such
// as `` `${Date.now()}` ``. Mask the surrounding text and delimiters.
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
      if (c === '\n') break; // An unclosed quote must not mask subsequent lines.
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
    while (k < n && /[a-z]/.test(src[k])) k++;
    blank(i, k);
    return k;
  }

  function maskTemplate(i) {
    blank(i, i + 1);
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
        // Recurse so an object literal or nested template's `}` does not end
        // this substitution. Strings and comments inside it remain masked.
        const end = scanCode(k + 2, true);
        if (end >= n) return n;
        blank(end, end + 1);
        k = end + 1;
        continue;
      }
      blank(k, k + 1);
      k++;
    }
    return k;
  }

  // With `stopAtCloseBrace`, return the substitution's depth-zero closing
  // brace without consuming it, so the caller can mask that delimiter.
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
        i++;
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

const IDENT_RE = /[A-Za-z_$][A-Za-z0-9_$]*/g;

// Control-flow syntax can resemble a method declaration. Treating
// `if (document) { … }` as a method would bind `document` and suppress every
// reference to that global in the file.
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

// Call only on masked text, so brackets in strings and comments cannot affect
// the depth count across all three bracket kinds.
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

// Taking every destructuring identifier as bound over-collects: `const { a: b }`
// registers both `a` and `b`. This can suppress a report, but cannot create a
// false positive. Imports and globals supplying the destructured value are
// checked separately.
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

// Binding collection is file-wide, so a local name suppresses global-reference
// reports even outside the binding's actual scope.
function declaredLocals(masked) {
  const names = new Set();

  // Collect destructured and comma-separated declarations too. Skip type
  // annotations and initialisers to the next top-level `,` or closing `;`/`)`.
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

  const fnRe = /\bfunction\s*\*?\s*[A-Za-z0-9_$]*\s*(?:<[^>]*>)?\s*\(/g;
  while ((m = fnRe.exec(masked)) !== null) {
    const open = m.index + m[0].length - 1;
    const close = matchingClose(masked, open);
    addParamNames(masked.slice(open + 1, close), names);
  }

  // Collect method parameters, such as `frames` in
  // `advanceGap(channel: string, frames: Frame[]): void {`, as local bindings.
  // Do not bind the method name: file-wide suppression would hide the global
  // `fetch` call in this example:
  //
  //     export class Bad {
  //       fetch(url: string): Promise<Response> { return fetch(url); }
  //     }
  //
  // A method named `frames` can therefore produce a false positive. Model
  // modules use plain functions, so prefer reporting that case to suppressing
  // real global references. The `TraceCache.frames(channel)` method in
  // `pwa/src/cache.ts` is outside the scan root and needs no exemption.
  //
  // Recognize methods by a `{` after the closing parenthesis and optional
  // return type. Exclude control-flow keywords so `if (document) {` cannot
  // register `document` as a binding and suppress a real violation.
  const methodRe =
    /(?:^|[\n{;}])[ \t]*(?:(?:public|private|protected|readonly|static|async|get|set|override|abstract)\s+)*([A-Za-z_$][A-Za-z0-9_$]*)\s*(?:<[^>()]*>)?\s*\(/g;
  while ((m = methodRe.exec(masked)) !== null) {
    if (NOT_A_METHOD_NAME.has(m[1])) continue;
    const open = m.index + m[0].length - 1;
    const close = matchingClose(masked, open);
    let k = close + 1;
    while (k < masked.length && /\s/.test(masked[k])) k++;
    if (masked[k] === ':') {
      // A `;` or `=` before the body opener rules out a method body.
      while (k < masked.length && masked[k] !== '{' && masked[k] !== ';' && masked[k] !== '=') k++;
    }
    if (masked[k] !== '{') continue;
    addParamNames(masked.slice(open + 1, close), names);
    methodRe.lastIndex = open + 1;
  }

  const catchRe = /\bcatch\s*\(/g;
  while ((m = catchRe.exec(masked)) !== null) {
    const open = m.index + m[0].length - 1;
    const close = matchingClose(masked, open);
    addParamNames(masked.slice(open + 1, close), names);
  }

  // Find arrow parameters backwards from `=>`, including `(a, b) =>`,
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
        // A return type follows the parameter list's closing parenthesis.
        let q = p;
        while (q >= 0 && masked[q] !== ')') q--;
        if (q >= 0) {
          const open = matchingOpenBackwards(masked, q);
          if (open >= 0) addParamNames(masked.slice(open + 1, q), names);
        }
      } else {
        names.add(word);
      }
      continue;
    }
    if (masked[j] === ')') {
      const open = matchingOpenBackwards(masked, j);
      if (open >= 0) addParamNames(masked.slice(open + 1, j), names);
    }
  }

  const importRe = /\bimport\b(?!\s*\()([^;=]*?)\bfrom\b/g;
  while ((m = importRe.exec(masked)) !== null) {
    addPatternNames(m[1].replace(/\btype\b/g, ' '), names);
  }

  return names;
}

function insideScanRoot(p) {
  const rel = relative(scanRoot, p);
  return rel !== '' && !rel.startsWith('..') && !isAbsolute(rel);
}

function specifierAllowed(file, spec, typeOnly) {
  if (!spec.startsWith('.')) return false;
  const resolved = resolve(dirname(file), spec);
  if (insideScanRoot(resolved)) return true;
  if (ALLOWED_ALWAYS.includes(spec) || allowedAlwaysPaths.has(resolved)) return true;
  if (ALLOWED_TYPE_ONLY.includes(spec) || allowedTypeOnlyPaths.has(resolved)) return typeOnly;
  return false;
}

// Require the keyword at its original offset in the mask to exclude matches
// inside comments or strings.
function isLiveAt(masked, index, keyword) {
  return masked.startsWith(keyword, index);
}

function checkImports(file, src, masked, report) {
  // Bound the import/export clause by `;` and `=` so a preceding statement
  // without a specifier cannot match the next statement's `from`.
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

  const bareRe = /\bimport\s*(['"])([^'"\n]*)\1/g;
  while ((m = bareRe.exec(src)) !== null) {
    if (!isLiveAt(masked, m.index, 'import')) continue;
    if (!specifierAllowed(file, m[2], false)) {
      report(m.index, 'import-whitelist', `side-effect import of \`${m[2]}\` is not on the whitelist`);
    }
  }

  // Dynamic imports load code at runtime, so type-only exceptions cannot apply.
  const dynRe = /\bimport\s*\(/g;
  while ((m = dynRe.exec(src)) !== null) {
    if (!isLiveAt(masked, m.index, 'import')) continue;
    const open = m.index + m[0].length - 1;
    // Match brackets on the mask so a specifier string's `)` cannot end the
    // call early. Read the argument from the unmasked source.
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

// Exempt properties such as `entry.location` and `entry?.location`, but keep
// spread operands (`...location`) as actual references.
function isMemberAccess(masked, idx) {
  let j = idx - 1;
  while (j >= 0 && /\s/.test(masked[j])) j--;
  if (j < 0 || masked[j] !== '.') return false;
  return !(j - 1 >= 0 && masked[j - 1] === '.');
}

// Declaration modifiers do not turn property keys into global references.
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

// Exempt object and interface keys, including members on their own lines.
// Require `:`/`?:` after the key and `{`, `,`, `;` or a line break before it,
// so a ternary expression such as `flag ? Date : other` remains checked.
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

// Permit absent scan roots so the checker can run before model files exist.
if (!existsSync(scanRoot) || !statSync(scanRoot).isDirectory()) {
  console.log(`${displayRoot} does not exist; nothing to check`);
  process.exit(0);
}

// Resolve TypeScript source behind ESM `.js` specifiers. A missing dependency
// source must fail the scan rather than silently escape it.
// Only scan these dependencies with the real model root. Fixtures override
// `argv[2]` with isolated files and need no sibling dependencies. Adding
// `Date.now()` to `parseActivity()` in `pwa/src/frame-body.ts` was reported
// as a global-reference violation by the real-root scan.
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

// Assert alignment for every file: offsets must identify the same source line
// in the original and mask. Masking errors can also blank remaining code and
// hide violations, so reject length or newline-position differences.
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
