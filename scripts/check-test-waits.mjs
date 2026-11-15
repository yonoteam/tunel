// A test waits on a condition, never on the clock. The only sleeps allowed are
// the named "nothing happens" intervals — `window(…)` in Rust, `testWindow(…)`
// in the PWA — and the wait cores themselves: crates/proto/src/testing.rs and
// crates/tunel-cp/src/testing.rs (outside every path scanned here), the body
// of `testWindow`, and the walkthrough's poll tick. A raw sleep or a
// hand-rolled deadline anywhere else is a wait that cannot say what it was
// waiting for, and a deadline someone will raise instead of reading why it
// expired.
//
// The same pass refuses the other thing a test must never do: reach the
// machine's real system manager. A test that sets the process-wide PATH to
// shadow a binary with a fake falls through to the real one whenever the fake
// cannot be executed, and a real `systemctl` run from a desktop session asks
// polkit, which shows a password dialog on the operator's desktop. So no test
// may set PATH for its whole process, and none may name `/usr/bin/systemctl`
// (or `/bin/systemctl`). A seam that takes the command by injection is the
// way to fake one. Child-scoped environments (`Command::env`, `spawnSync`'s
// `env`) are not process state and are not flagged here. This rule also
// covers each crate's in-source test modules, under any module name. They are
// found by walking the module tree from each crate root the way rustc reads
// it: an inline one (`#[cfg(test)] mod x {`) is scanned from that line on, and
// one kept in its own file (`#[cfg(test)] mod x;`, with or without `#[path]`)
// is scanned whole, with every module declared below it. The shim's test
// module, wherever its files are, also gets the sleep and deadline rules.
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

// Applies to every scanned file, Rust and PWA alike, with no exemption. Matched
// against the whole text, not line by line: rustfmt wraps a long call as
// `set_var(` on one line and `"PATH",` on the next, which a line-based rule
// never sees. A finding is reported at the line where its match starts.
const SYSTEM = [
  /\b(set_var|remove_var)\s*\(\s*"PATH"/g,
  /process\.env(\.PATH\b|\[\s*['"`]PATH['"`]\s*\])\s*(\+?=(?!=))/g,
  /\bdelete\s+process\.env(\.PATH\b|\[\s*['"`]PATH['"`]\s*\])/g,
  /\bvi\s*\.\s*stubEnv\s*\(\s*['"`]PATH['"`]/g,
  /\bObject\s*\.\s*assign\s*\(\s*process\.env\s*,\s*\{[^}]*\bPATH\b/g,
  /(^|[^\w.-])\/(usr\/)?bin\/systemctl\b/gm,
];

// The lines from a function's head to its closing `}` at column 0.
function body(lines, head) {
  const start = lines.findIndex((l) => head.test(l));
  const end = lines.findIndex((l, i) => i > start && l === '}');
  return (i) => start >= 0 && i >= start && i <= end;
}

// Per file, which lines are a wait core rather than a test.
const CORES = {
  'pwa/test/helpers/test-window.ts': (lines) => body(lines, /^export async function testWindow\(/),
  // The tick `until` polls on: the `sleep` definition is exempt only while
  // every call to it is inside `until`.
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

// In-source test modules. A test module is a `mod` item under `#[cfg(test)]`;
// a `#[cfg(test)]` function beside it is product code compiled for tests, and
// a module declared without the attribute is product code.
const MOD = /^(?:pub(?:\([^)]*\))?\s+)?mod\s+(\w+)\s*([{;])/;
const PATH_ATTR = /^#\[path\s*=\s*"([^"]+)"\]/;
// Every `mod` item in a file, with the attributes written directly above it
// and the inline modules it is written inside. An inline module ends at the
// `}` on a line of its own at the indentation it opened with, which is where
// rustfmt puts it.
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

// path -> { from, rust }: the first test line of each in-source test file, and
// whether the sleep and deadline rules apply to it as well as the system rule.
const inSource = new Map();
const unresolved = [];
const scan = (path, from, rust) => {
  const had = inSource.get(path);
  inSource.set(path, { from: Math.min(from, had?.from ?? from), rust: rust || (had?.rust ?? false) });
};
// The module tree, as rustc reads it. One file can be included more than once
// and differently each time, so what is known about it belongs to the
// inclusion: whether its child modules are beside it (a crate root, a
// `mod.rs`, or any file named by `#[path]`) or in the directory named after
// it, and whether it was reached through a test module. A file reached that
// way is a test from its first line.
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
