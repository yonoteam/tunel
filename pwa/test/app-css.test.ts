import { test, expect } from 'vitest';
import { readFileSync } from 'node:fs';
import path from 'node:path';

const CSS_PATH = path.join(__dirname, '../public/app.css');

// Mobile Safari treats the first tap on an element with an active :hover
// rule as a hover, not a tap: it applies the hover state and swallows the
// tap, so the control needs a second tap to actually activate. Every
// :hover rule in app.css therefore has to sit inside an
// `@media (hover: hover)` block, which is true only on a device that can
// actually hover. This reads the real stylesheet bytes — not a copy edited
// for the test — so a :hover rule added later without the guard fails here
// too, not just the seven known today.
test('every :hover rule in app.css is scoped to a real pointer', () => {
  const css = readFileSync(CSS_PATH, 'utf8');
  const unguarded = findUnguardedHoverRules(css);
  expect(unguarded).toEqual([]);
});

// Returns one description per `:hover` that is not inside an `@media`
// block whose own condition contains `hover: hover`. Comments are blanked
// to spaces (same length, so character offsets and line numbers stay true
// to the original) before scanning, so a `:hover` mentioned only in prose —
// this file's own guard comment, for instance — is never counted as a rule.
function findUnguardedHoverRules(css: string): string[] {
  const blanked = css.replace(/\/\*[\s\S]*?\*\//g, (m) => m.replace(/[^\n]/g, ' '));

  // The byte ranges of every @media block whose condition contains
  // `hover: hover`, found by brace depth rather than the first `}` — a rule
  // inside the block has its own closing brace before the block's real end.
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

// iOS Safari zooms the page into any focused field whose font size is below
// 16px, and does not zoom back out once the field blurs — the operator's
// next tap is then spent on the browser's own zoom handling instead of
// reaching the control underneath it. Every focusable field (input,
// textarea, select) in app.css must therefore set a font size of at least
// 16px if it sets one at all. This reads the real stylesheet bytes — not a
// copy edited for the test — so a field added later below 16px fails here
// too, not just the two known today.
test('every focusable field in app.css sets a font size of at least 16px', () => {
  const css = readFileSync(CSS_PATH, 'utf8');
  const undersized = findUndersizedFocusableFields(css);
  expect(undersized).toEqual([]);
});

// Returns one description per `font-size` declaration below 16px whose
// enclosing rule's selector targets a focusable field (input, textarea or
// select as a real selector component, not merely as a substring of a class
// name like `.multi-select`). Comments are blanked first, same as above.
function findUndersizedFocusableFields(css: string): string[] {
  const blanked = css.replace(/\/\*[\s\S]*?\*\//g, (m) => m.replace(/[^\n]/g, ' '));

  const undersized: string[] = [];
  const sizeRe = /font-size\s*:\s*([\d.]+)px/g;
  let m: RegExpExecArray | null;
  while ((m = sizeRe.exec(blanked))) {
    const size = parseFloat(m[1] ?? '');
    if (size >= 16) continue;

    // The declaration's own rule is bounded by the nearest `{` before it and
    // the selector is whatever sits between that and the previous `}`.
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

// Operator, 2026-10-27: "the colours are different (lighter) from the black
// background". The browser chrome and the install splash take these, so each
// is the app's own ground in its scheme.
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
