import { readdirSync } from 'node:fs';
import path from 'node:path';

export function headlessShellCandidates(home) {
  const cache = path.join(home, '.cache', 'ms-playwright');
  let entries;
  try {
    entries = readdirSync(cache, { withFileTypes: true });
  } catch (err) {
    if (err.code === 'ENOENT') return [];
    throw err;
  }

  return entries
    .filter((entry) => entry.isDirectory() && /^chromium_headless_shell-[0-9]+$/.test(entry.name))
    .sort((a, b) => Number(b.name.slice('chromium_headless_shell-'.length)) - Number(a.name.slice('chromium_headless_shell-'.length)))
    .map((entry) => path.join(cache, entry.name, 'chrome-headless-shell-linux64', 'chrome-headless-shell'));
}
