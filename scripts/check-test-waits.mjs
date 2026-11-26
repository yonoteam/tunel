// Tests must wait on a condition so a timeout identifies the unmet condition,
// rather than adding a delay or a local deadline that can be raised without
// diagnosing the failure. Sleeps are allowed only in named "nothing happens"
// intervals (`window(…)` in Rust, `testWindow(…)` in the PWA) and wait cores:
// crates/proto/src/testing.rs and crates/tunel-cp/src/testing.rs (outside this
// scan), the `testWindow` body, and the walkthrough polling tick.
//
// Tests must not reach the real system manager. A process-wide PATH override
// can fall through to a real binary when a fake cannot execute. Running the
// real `systemctl` from a desktop session invokes polkit and can show the
// operator a password dialog. Inject the fake command instead of changing
// process-wide PATH or naming `/usr/bin/systemctl` or `/bin/systemctl`.
// Child-only environments (`Command::env`, `spawnSync`'s `env`) are permitted.
// Follow the Rust module tree to apply the system-manager rule to in-source
// test modules under any name. Scan inline `#[cfg(test)]` modules from their
// declaration onward and external test modules, including `#[path]` modules,
// in full with their descendants. Apply sleep and deadline rules to the shim's
// test modules as well, wherever their files are located.
//
// usage: node scripts/check-test-waits.mjs [--list] [repo-root]
//   --list  print each in-source test file scanned, with its rules, and exit
import { readdirSync, readFileSync, existsSync } from 'node:fs';
import { basename, dirname, join, relative } from 'node:path';

const args = process.argv.slice(2);
const list = args.includes('--list');
const root = args.find((a) => !a.startsWith('--')) ?? process.cwd();

const RUST = { patterns: [/\bsleep\s*\(/, /Instant::now\(\)\s*\+/], allow: /\bwindow\(/ };
const PWA = {
  patterns: [/new Promise\b.*setTimeout\(\s*(r|res|resolve)\s*[,)]/, /\.waitForTimeout\(/],
  allow: /\btestWindow\(/,
};

// Apply these rules to every scanned file without exemptions. Match the whole
// text because rustfmt can split `set_var(` and `"PATH",` across lines, which
// a line-based rule would miss. Report the line where each match starts.
const SYSTEM = [
  /\b(set_var|remove_var)\s*\(\s*"PATH"/g,
  /process\.env(\.PATH\b|\[\s*['"`]PATH['"`]\s*\])\s*(\+?=(?!=))/g,
  /\bdelete\s+process\.env(\.PATH\b|\[\s*['"`]PATH['"`]\s*\])/g,
  /\bvi\s*\.\s*stubEnv\s*\(\s*['"`]PATH['"`]/g,
  /\bObject\s*\.\s*assign\s*\(\s*process\.env\s*,\s*\{[^}]*\bPATH\b/g,
  /(^|[^\w.-])\/(usr\/)?bin\/systemctl\b/gm,
];

// The end marker assumes a top-level function's closing brace is at column zero.
function body(lines, head) {
  const start = lines.findIndex((l) => head.test(l));
  const end = lines.findIndex((l, i) => i > start && l === '}');
  return (i) => start >= 0 && i >= start && i <= end;
}

// Exempt wait implementations from rules intended for their callers.
const CORES = {
  'pwa/test/helpers/test-window.ts': (lines) => body(lines, /^export async function testWindow\(/),
  // Exempt the polling `sleep` definition only if all calls remain in `until`.
  'pwa/test/walkthrough/server.ts': (lines) => {
    const inUntil = body(lines, /^export async function until\b/);
    const def = lines.findIndex((l) => /^const sleep = /.test(l));
    const outside = lines.some((l, i) => i !== def && /\bsleep\(/.test(l) && !inUntil(i));
    return (i) => !outside && i === def;
  },
};

function walk(dir, keep) {
  if (!existsSync(dir)) return [];
  return readdirSync(dir, { withFileTypes: true }).flatMap((e) => {
    const path = join(dir, e.name);
    if (e.isDirectory()) return e.name === 'node_modules' ? [] : walk(path, keep);
    return keep(e.name) ? [path] : [];
  });
}

const crates = existsSync(join(root, 'crates')) ? readdirSync(join(root, 'crates')) : [];
const targets = [
  ...crates.flatMap((c) => walk(join(root, 'crates', c, 'tests'), (n) => n.endsWith('.rs')))
    .map((path) => ({ path, rules: RUST, from: 0 })),
  ...walk(join(root, 'pwa', 'test'), (n) => /\.(ts|mts|js|mjs)$/.test(n))
    .map((path) => ({ path, rules: PWA, from: 0 })),
];

// Only a `mod` item under `#[cfg(test)]` identifies a test module here.
// A test-only function does not make adjacent product code a test module.
// Modules without the attribute are product code unless nested in a test module
// or reached through an external test module's declarations.
const MOD = /^(?:pub(?:\([^)]*\))?\s+)?mod\s+(\w+)\s*([{;])/;
const PATH_ATTR = /^#\[path\s*=\s*"([^"]+)"\]/;
// Associate each `mod` with its attributes and enclosing inline modules.
// Assume rustfmt's closing-brace layout: a standalone `}` at the indentation
// where the inline module opened.
function modItems(lines) {
  const items = [];
  const open = [];
  let attrs = [];
  lines.forEach((raw, line) => {
    const l = raw.trim();
    const indent = raw.length - raw.trimStart().length;
    if (l.startsWith('//')) return;
    if (l.startsWith('#[')) {
      attrs.push(l);
      return;
    }
    if (l === '}' && open.at(-1)?.indent === indent) open.pop();
    const m = MOD.exec(l);
    if (m) {
      const item = {
        line,
        name: m[1],
        inline: m[2] === '{',
        test: attrs.includes('#[cfg(test)]') || open.some((o) => o.test),
        path: attrs.map((a) => PATH_ATTR.exec(a)?.[1]).find(Boolean),
        within: open.map((o) => o.name),
      };
      items.push(item);
      if (item.inline && !l.endsWith('}')) open.push({ name: item.name, indent, test: item.test });
    }
    attrs = [];
  });
  return items;
}

// Each entry records the first test line and whether sleep and deadline rules
// apply in addition to the system-manager rule.
const inSource = new Map();
const unresolved = [];
const scan = (path, from, rust) => {
  const had = inSource.get(path);
  inSource.set(path, { from: Math.min(from, had?.from ?? from), rust: rust || (had?.rust ?? false) });
};
// Track each inclusion separately: one file can be included with different
// module directories or test rules. Children are beside crate roots, `mod.rs`
// and `#[path]` files, or under the directory named after other modules.
// A file included through a test module is test code from its first line.
const resident = join(root, 'crates/tunel-cp/src/bin/tunel-resident.rs');
const visited = new Set();
function visit(file, ownsDir, test, rust) {
  const key = [file, ownsDir, test, rust].join(' ');
  if (visited.has(key)) return;
  visited.add(key);
  if (test) scan(file, 0, rust);
  const strict = rust || file === resident;
  const children = ownsDir ? dirname(file) : join(dirname(file), basename(file, '.rs'));
  for (const item of modItems(readFileSync(file, 'utf8').split('\n'))) {
    if (item.inline) {
      if (item.test) scan(file, item.line, strict);
      continue;
    }
    const dir = join(children, ...item.within);
    const flat = join(dir, `${item.name}.rs`);
    const target = item.path
      ? join(item.within.length ? dir : dirname(file), item.path)
      : existsSync(flat) ? flat : join(dir, item.name, 'mod.rs');
    if (!existsSync(target)) {
      unresolved.push(`${relative(root, file)}:${item.line + 1}: mod ${item.name}; -> ${relative(root, target)}`);
      continue;
    }
    const mine = Boolean(item.path) || basename(target) === 'mod.rs';
    visit(target, mine, test || item.test, item.test ? strict : rust);
  }
}
for (const crate of crates) {
  const src = join(root, 'crates', crate, 'src');
  const bins = existsSync(join(src, 'bin')) ? readdirSync(join(src, 'bin'), { withFileTypes: true }) : [];
  [
    join(src, 'lib.rs'),
    join(src, 'main.rs'),
    ...bins.map((e) => (e.isDirectory() ? join(src, 'bin', e.name, 'main.rs') : join(src, 'bin', e.name))),
  ].filter((f) => f.endsWith('.rs') && existsSync(f)).forEach((f) => visit(f, true, false, false));
}
if (unresolved.length) {
  console.error(unresolved.join('\n'));
  console.error(`\n${unresolved.length} module(s) whose file was not found, so the tests below them would go unscanned.`);
  process.exit(1);
}
if (list) {
  [...inSource].sort(([a], [b]) => (a < b ? -1 : 1))
    .forEach(([path, { rust }]) => console.log(`${rust ? 'RUST+SYSTEM' : 'SYSTEM'} ${relative(root, path)}`));
  process.exit(0);
}
const sourceTests = [];
for (const [path, { from, rust }] of inSource) {
  if (rust) targets.push({ path, rules: RUST, from });
  else sourceTests.push({ path, from });
}

const found = [];
const system = [];
// Comment lines and lines before `from` are blanked, never removed, so an
// offset still maps to the line it came from.
const flagSystem = (name, lines, from) => {
  const text = lines.map((l, i) => (i < from || l.trim().startsWith('//') ? '' : l)).join('\n');
  const hit = new Set();
  for (const p of SYSTEM) {
    for (const m of text.matchAll(p)) {
      const start = m.index + (m[0].length - m[0].trimStart().length);
      hit.add(text.slice(0, start).split('\n').length - 1);
    }
  }
  [...hit].sort((a, b) => a - b).forEach((i) => system.push(`${name}:${i + 1}: ${lines[i].trim()}`));
};
for (const { path, rules, from } of targets) {
  const name = relative(root, path);
  const lines = readFileSync(path, 'utf8').split('\n');
  const core = CORES[name]?.(lines) ?? (() => false);
  flagSystem(name, lines, from);
  lines.forEach((line, i) => {
    if (i < from || line.trim().startsWith('//')) return;
    if (core(i) || rules.allow.test(line)) return;
    if (rules.patterns.some((p) => p.test(line))) found.push(`${name}:${i + 1}: ${line.trim()}`);
  });
}
for (const { path, from } of sourceTests) {
  const name = relative(root, path);
  flagSystem(name, readFileSync(path, 'utf8').split('\n'), from);
}

if (system.length) {
  console.error(system.join('\n'));
  console.error(`\n${system.length} test line(s) that can reach the real system manager. A test must not ` +
    'set PATH for its whole process (a fake it cannot execute falls through to the real binary) and ' +
    'must not name /usr/bin/systemctl. Inject the command instead, as the updater\'s Restarter does.');
}
if (found.length) {
  console.error(found.join('\n'));
  console.error(`\n${found.length} raw sleep(s) or hand-rolled deadline(s) in tests. Wait on a signal, or ` +
    'use wait/wait_past (Rust) or until (PWA); a deliberate "nothing happens" interval is ' +
    'window(d, why) in Rust and testWindow(ms, why) in the PWA.');
}
if (found.length || system.length) process.exit(1);
console.log(`test-waits: ${targets.length} files clean`);
