// Measure real views and app.css in Chromium against the 44px minimum.
// jsdom returns zero geometry, so it cannot validate layout: four 24px
// controls shipped while jsdom tests passed. Bundle the views as an IIFE
// and inline the stylesheet to avoid file-page ES module restrictions and
// the need for localhost HTTP in this environment.
// Run `npm run check:targets` from pwa/. It requires an installed Chromium
// binary and is separate from `npm test`.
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
// Keep evidence under the project's ignored tmp directory and overwrite
// it on each run, avoiding system temporary paths and deletion.
const scratchDir = path.resolve(pwaRoot, '..', 'tmp', 'target-check');
const scheme = process.env.TARGET_CHECK_COLOR_SCHEME === 'dark' ? 'dark' : 'light';
const modeDir = path.join(scratchDir, scheme);

const CHROME_CANDIDATES = [
  process.env.CHROME_PATH,
  // Prefer the dedicated headless binary. The full browser with
  // `--headless=new --dump-dom` hung in Google Cloud Messaging retries
  // despite disabled background networking, producing no DOM and leaving
  // touch targets unmeasured.
  ...headlessShellCandidates(os.homedir()),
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

// Only the full browser accepts `--headless=new`. Detect the headless
// shell by binary basename rather than Playwright cache directory, so
// distro packages, symlinks and copies outside that directory are classified
// by their executable name.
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
    // The headless shell rejects `--headless=new` because it is already
    // headless. Add the flag only for the full-browser fallback.
    ...(isFullBrowser(chrome) ? ['--headless=new'] : []),
    ...(scheme === 'dark' ? ['--force-dark-mode'] : []),
    '--disable-gpu', '--no-sandbox', '--dump-dom',
    // Suppress startup network and profile activity in the full-browser
    // fallback. These flags are harmless on the headless shell.
    '--no-first-run', '--no-default-browser-check',
    '--disable-background-networking', '--disable-sync', '--disable-crash-reporter',
    // Use a project-local profile. Chromium otherwise requires a unique
    // system temporary directory and fails to start where none is available.
    `--user-data-dir=${path.join(modeDir, 'chrome-profile')}`,
    `file://${htmlPath}`,
  ];

  let dumped;
  try {
    dumped = execFileSync(chrome, args, {
      encoding: 'utf8',
      stdio: ['ignore', 'pipe', 'pipe'],
      // Bound browser execution so a hang produces a diagnosable gate failure.
      timeout: 90_000,
      killSignal: 'SIGKILL',
      // The dump carries the inlined harness script, which bundles the
      // editor. Past the default 1 MiB, Node kills the browser with this same
      // signal and the failure reads as a hang.
      maxBuffer: 64 * 1024 * 1024,
    });
  } catch (err) {
    const stderr = err.stderr ? String(err.stderr).trim() : '';
    // The timeout kills with SIGKILL. Other failures, such as unsupported
    // flags, can exit immediately without a signal. Report those separately
    // so an early exit is not misdiagnosed as a hang.
    const summary = err.signal === 'SIGKILL'
      ? 'the browser did not produce a DOM within 90s'
      : 'the browser exited before producing a DOM';
    throw new Error(
      `${summary} (signal=${err.signal ?? 'none'}, status=${err.status ?? 'none'}). ` +
      `Its stderr:\n${stderr || '(nothing)'}`,
    );
  }

  // Save the DOM dump beside the page for diagnosing empty results.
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

// Let preflight report the selected browser without building or launching it.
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
