import { test, expect } from 'vitest';
import { readFileSync } from 'node:fs';
import path from 'node:path';

const CSS_PATH = path.join(__dirname, '../public/app.css');

// Mobile Safari can consume the first tap as hover activation, requiring a second tap
// to activate the control. Restrict stylesheet hover rules to `@media (hover: hover)`
// so touch controls activate on the first tap. Read the shipped stylesheet to include
// future rules.
test('every :hover rule in app.css is scoped to a real pointer', () => {
  const css = readFileSync(CSS_PATH, 'utf8');
  const unguarded = findUnguardedHoverRules(css);
  expect(unguarded).toEqual([]);
});

// Blank comments with equal-length spaces to preserve offsets and line numbers while
// excluding prose mentions of `:hover`.
function findUnguardedHoverRules(css: string): string[] {
  const blanked = css.replace(/\/\*[\s\S]*?\*\//g, (m) => m.replace(/[^\n]/g, ' '));

  // Track nested braces because a rule's closing brace precedes its enclosing media
  // block's closing brace.
  const guardedRanges: Array<[number, number]> = [];
  const mediaRe = /@media\s*([^{]*)\{/g;
  let m: RegExpExecArray | null;
  while ((m = mediaRe.exec(blanked))) {
    const condition = m[1] ?? '';
    const bodyStart = m.index + m[0].length;
    let depth = 1;
    let i = bodyStart;
    for (; i < blanked.length && depth > 0; i++) {
      if (blanked[i] === '{') depth++;
      else if (blanked[i] === '}') depth--;
    }
    if (/hover\s*:\s*hover/.test(condition)) {
      guardedRanges.push([bodyStart, i]);
    }
  }
  const isGuarded = (idx: number) => guardedRanges.some(([start, end]) => idx >= start && idx < end);

  const unguarded: string[] = [];
  const hoverRe = /:hover\b/g;
  while ((m = hoverRe.exec(blanked))) {
    if (isGuarded(m.index)) continue;
    const line = blanked.slice(0, m.index).split('\n').length;
    const lineText = (css.split('\n')[line - 1] ?? '').trim();
    unguarded.push(`line ${line}: ${lineText}`);
  }
  return unguarded;
}

// iOS Safari zooms focused fields with font sizes below 16px and can retain that zoom
// after blur. The next tap can then operate browser zoom instead of the control. Check
// the shipped stylesheet so new input, textarea and select rules also obey the minimum.
test('every focusable field in app.css sets a font size of at least 16px', () => {
  const css = readFileSync(CSS_PATH, 'utf8');
  const undersized = findUndersizedFocusableFields(css);
  expect(undersized).toEqual([]);
});

// Match element selectors rather than class-name substrings such as `.multi-select`.
// Blank comments as in the hover scanner.
function findUndersizedFocusableFields(css: string): string[] {
  const blanked = css.replace(/\/\*[\s\S]*?\*\//g, (m) => m.replace(/[^\n]/g, ' '));

  const undersized: string[] = [];
  const sizeRe = /font-size\s*:\s*([\d.]+)px/g;
  let m: RegExpExecArray | null;
  while ((m = sizeRe.exec(blanked))) {
    const size = parseFloat(m[1] ?? '');
    if (size >= 16) continue;

    const braceStart = blanked.lastIndexOf('{', m.index);
    if (braceStart === -1) continue;
    const boundary = blanked.lastIndexOf('}', braceStart);
    const selector = blanked.slice(boundary + 1, braceStart);
    if (!/(^|[^\w-])(input|textarea|select)(?![\w-])/.test(selector)) continue;

    const line = blanked.slice(0, m.index).split('\n').length;
    const lineText = (css.split('\n')[line - 1] ?? '').trim();
    undersized.push(`line ${line}: ${lineText}`);
  }
  return undersized;
}

// Browser chrome and the installation splash use these colors. Match the app background
// in each color scheme to avoid a lighter border around the page.
// Lighter surrounding colors were visible against the black app background.
test('the theme colour and the splash background are the app ground', () => {
  const html = readFileSync(path.join(__dirname, '../public/index.html'), 'utf8');
  const meta = (scheme: 'light' | 'dark'): string | null => {
    const m = html.match(new RegExp(`<meta\\s+name="theme-color"\\s+content="([^"]+)"\\s+media="\\(prefers-color-scheme:${scheme}\\)"`));
    return m ? m[1]! : null;
  };
  expect(meta('light')).toBe('#E7EAE5');
  expect(meta('dark')).toBe('#0A1211');
  const manifest = JSON.parse(readFileSync(path.join(__dirname, '../public/manifest.webmanifest'), 'utf8'));
  expect(manifest.background_color).toBe('#E7EAE5');
  expect(manifest.theme_color).toBe('#E7EAE5');
});

// Mutation: use `.file-body .md h1, h2` without :is.
test('every rule that reads --text-zoom is scoped to a file body or a reader', () => {
  const css = readFileSync(CSS_PATH, 'utf8').replace(/\/\*[\s\S]*?\*\//g, '');
  const bad: string[] = [];
  for (const match of css.matchAll(/([^{}]+)\{([^{}]*)\}/g)) {
    if (!match[2]!.includes('--text-zoom')) continue;
    const selector = match[1]!.trim();
    const parts = selector.split(/,(?![^()]*\))/);
    for (const part of parts) {
      const s = part.trim();
      if (!s.startsWith('.file-body') && !s.startsWith('.reader') && !s.startsWith(':is([data-file-body], [data-reader-scroll])')) bad.push(s);
    }
  }
  expect(bad).toEqual([]);
});

// Mutation: set touch-action on the file body alone.
test('two fingers anywhere inside a file body or a reader are left to text zoom', () => {
  const css = readFileSync(CSS_PATH, 'utf8').replace(/\/\*[\s\S]*?\*\//g, '');
  const rule = [...css.matchAll(/([^{}]+)\{([^{}]*)\}/g)].find((m) => /touch-action:\s*pan-x pan-y/.test(m[2]!) && m[1]!.includes('[data-file-body]'));
  const selectors = rule![1]!.split(/,(?![^()]*\))/).map((s) => s.trim());
  expect(selectors).toContain(':where([data-file-body], [data-reader-scroll]) *');
});
