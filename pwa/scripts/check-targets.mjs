// Renders the actual list/browse views against the actual app.css in a real
// (headless) browser and fails if any button or input is under the project's
// 44px touch-target minimum.
//
// Why not jsdom: jsdom's layout engine returns 0 for every
// getBoundingClientRect(), so a unit test asserting on measured height can
// never fail no matter what the CSS says or doesn't say — which is exactly
// how four controls shipped at 24px while every jsdom-based test stayed
// green. This script is the check that catches that class of defect: it
// bundles the real view modules as an IIFE (a file:// page cannot load ES
// modules, and localhost HTTP is unavailable in this environment — bundling
// and inlining sidesteps both), inlines the real stylesheet, and measures
// real layout in real Chromium.
//
// Run it explicitly with `npm run check:targets` from pwa/. It is not part of
// `npm test`: it depends on a Chromium binary being present on disk, which
// the rest of the suite does not require.
import * as esbuild from 'esbuild';
import { readFile, writeFile, mkdir } from 'node:fs/promises';
import { existsSync } from 'node:fs';
import { execFileSync } from 'node:child_process';
import { JSDOM } from 'jsdom';
import path from 'node:path';
import os from 'node:os';
import { fileURLToPath } from 'node:url';
import { headlessShellCandidates } from './chrome-candidates.mjs';

const here = path.dirname(fileURLToPath(import.meta.url));
const pwaRoot = path.resolve(here, '..');
// Kept under the project's own tmp/ directory (git-ignored) rather than a
// system temp path,
// and overwritten in place on every run rather than deleted — nothing in
// this script ever calls rm.
const scratchDir = path.resolve(pwaRoot, '..', 'tmp', 'target-check');
const scheme = process.env.TARGET_CHECK_COLOR_SCHEME === 'dark' ? 'dark' : 'light';
const modeDir = path.join(scratchDir, scheme);

const CHROME_CANDIDATES = [
  process.env.CHROME_PATH,
  // The dedicated headless binary, which is what --dump-dom exists for. The
  // full browser under --headless=new starts, populates a profile, and then
  // never returns a DOM — it sits in Google Cloud Messaging registration
  // retries that no --disable-background-networking suppresses. That hang
  // read for a whole stage as "the gate has not been run", and the 44px rule
  // went unmeasured across every control added in it.
  ...headlessShellCandidates(os.homedir()),
  path.join(os.homedir(), '.cache/ms-playwright/chromium-1232/chrome-linux64/chrome'),
].filter(Boolean);

function findChrome() {
  for (const candidate of CHROME_CANDIDATES) {
    if (existsSync(candidate)) return candidate;
  }
  throw new Error(
    `no Chromium binary found (tried: ${CHROME_CANDIDATES.join(', ')}). ` +
    'Set CHROME_PATH to a headless-capable Chromium/Chrome binary.',
  );
}

// Only the full browser binary accepts --headless=new; the dedicated headless
// shell errors out on it. Keyed on the binary's own basename rather than the
// Playwright cache directory it happens to live in — a CHROME_PATH pointing
// at a distro package, a symlink, or a renamed copy would still sit outside
// any "chromium_headless_shell" *directory*, but both binaries are named for
// what they are, so the basename is true of the binary wherever it lives.
function isFullBrowser(chromePath) {
  return path.basename(chromePath) !== 'chrome-headless-shell';
}

async function main() {
  await mkdir(modeDir, { recursive: true });

  const bundle = await esbuild.build({
    entryPoints: [path.join(here, 'target-check-harness.ts')],
    bundle: true,
    format: 'iife',
    target: 'es2022',
    write: false,
  });
  const harnessJs = bundle.outputFiles[0].text;
  const appCss = await readFile(path.join(pwaRoot, 'public/app.css'), 'utf8');

  const html = `<!doctype html>
<html><head><meta charset="utf-8">
<style>${appCss}</style>
</head><body>
<pre id="results" style="display:none"></pre>
<script>${harnessJs}</script>
<script>
  window.__TARGET_EXPECTED_SCHEME__ = '${scheme}';
  document.getElementById('results').textContent = JSON.stringify(window.__TARGET_CHECK__());
</script>
</body></html>`;

  const htmlPath = path.join(modeDir, 'harness.html');
  await writeFile(htmlPath, html, 'utf8');

  const chrome = findChrome();
  const args = [
    // The headless shell (the preferred candidate) does not accept
    // --headless=new — it is headless-only already. Only the full browser
    // fallback needs telling.
    ...(isFullBrowser(chrome) ? ['--headless=new'] : []),
    ...(scheme === 'dark' ? ['--force-dark-mode'] : []),
    '--disable-gpu', '--no-sandbox', '--dump-dom',
    // Belt and suspenders against the full-browser fallback's startup
    // network/profile chatter; harmless no-ops on the headless shell.
    '--no-first-run', '--no-default-browser-check',
    '--disable-background-networking', '--disable-sync', '--disable-crash-reporter',
    // Its own profile, under the project's scratch directory. Left to itself
    // Chromium wants a unique directory under the system temp path, and
    // refuses to start at all where it cannot have one.
    `--user-data-dir=${path.join(modeDir, 'chrome-profile')}`,
    `file://${htmlPath}`,
  ];

  let dumped;
  try {
    dumped = execFileSync(chrome, args, {
      encoding: 'utf8',
      stdio: ['ignore', 'pipe', 'pipe'],
      // A gate that hangs is worse than one that fails: a failure is
      // diagnosable and a hang was read for a whole stage as "not run yet".
      timeout: 90_000,
      killSignal: 'SIGKILL',
    });
  } catch (err) {
    const stderr = err.stderr ? String(err.stderr).trim() : '';
    // execFileSync kills with `killSignal` (SIGKILL, above) only when the
    // 90s timeout actually fires. Any other failure — e.g. an unsupported
    // flag on the chosen binary — exits immediately with no signal, and
    // reporting it as a timeout would send the next reader chasing a hang
    // that never happened.
    const summary = err.signal === 'SIGKILL'
      ? 'the browser did not produce a DOM within 90s'
      : 'the browser exited before producing a DOM';
    throw new Error(
      `${summary} (signal=${err.signal ?? 'none'}, status=${err.status ?? 'none'}). ` +
      `Its stderr:\n${stderr || '(nothing)'}`,
    );
  }

  // Kept beside the page it came from: when the page produces nothing, what it
  // did produce is the only evidence there is, and it is otherwise discarded.
  const dumpPath = path.join(modeDir, 'dump.html');
  await writeFile(dumpPath, dumped, 'utf8');

  const dom = new JSDOM(dumped);
  const resultsEl = dom.window.document.getElementById('results');
  if (!resultsEl || !resultsEl.textContent) {
    throw new Error(
      `the ${scheme} harness page produced no #results content — did the bundled script throw? the dump is at ${dumpPath}`,
    );
  }
  /** @type {{name: string, failures: string[]}[]} */
  const results = JSON.parse(resultsEl.textContent);

  let anyFailed = false;
  for (const { name, failures } of results) {
    if (failures.length === 0) {
      console.log(`ok   [${scheme}] ${name}`);
    } else {
      anyFailed = true;
      console.log(`FAIL [${scheme}] ${name}`);
      for (const f of failures) console.log(`       ${f}`);
    }
  }

  if (anyFailed) {
    console.error('\nsome screens failed a layout check');
    process.exit(1);
  }
  console.log(`\nevery screen passes: ${scheme} touch targets, and where the composer draws its focus ring`);
}

// `--print-browser`: which browser the check would use, and nothing else, so
// a preflight can ask in a moment without building or launching anything.
if (process.argv[2] === '--print-browser') {
  try {
    console.log(findChrome());
  } catch (err) {
    console.error(err.message);
    process.exit(1);
  }
} else {
  main().catch((err) => {
    console.error(err);
    process.exit(1);
  });
}
