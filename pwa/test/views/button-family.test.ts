// One family of buttons and one slider spacing, written once in the
// stylesheet. Geometry itself is measured by the device layer
// (`test/device/stories-sliders.test.ts`); this guards against the retired
// classes coming back and against a slider container spacing itself again.
import { test, expect } from 'vitest';
import { readFileSync, readdirSync } from 'node:fs';
import path from 'node:path';

const APP_CSS = readFileSync(path.join(__dirname, '../../public/app.css'), 'utf8');
const VIEWS = path.join(__dirname, '../../src/views');
const SOURCES = readdirSync(VIEWS).filter((f) => f.endsWith('.ts'))
  .map((f) => [f, readFileSync(path.join(VIEWS, f), 'utf8')] as const);

// Mutation: put `.bulk-removal-controls .btn--danger` back; the first
// assertion fails.
test('the retired Remove and text-button classes are gone from the stylesheet and the views', () => {
  for (const retired of ['btn--danger', 'home-edit-button', 'spawned-edit-button', 'gear-btn']) {
    expect(APP_CSS, retired).not.toContain(retired);
    for (const [file, text] of SOURCES) expect(text, `${file} uses ${retired}`).not.toContain(retired);
  }
  expect(APP_CSS).not.toMatch(/\.remove\b/);
  for (const [file, text] of SOURCES) expect(text, file).not.toContain("className: 'remove'");
});

// Mutation: write `padding:10px 14px` back on `.haltbar`; it no longer
// names the shared edge.
test('every container of a screen-wide slider takes the one slider edge', () => {
  const rule = (selector: string): string => {
    const at = APP_CSS.indexOf(`${selector}{`);
    expect(at, selector).toBeGreaterThanOrEqual(0);
    return APP_CSS.slice(at, APP_CSS.indexOf('}', at));
  };
  expect(APP_CSS).toMatch(/--slider-edge:\s*14px;/);
  for (const selector of ['.composer', '.haltbar', '.native-actionbar > .slider', '.settings-screen .setgrp .slider']) {
    expect(rule(selector), selector).toContain('var(--slider-edge)');
  }
});

// Mutation: set the Files button's size inline again; the scan names it.
test('no button in the views is sized by an inline style', () => {
  const sizing = /(?:style\.cssText\s*=\s*['"`][^'"`]*(?:min-)?(?:width|height):\s*44px|\.style\.(?:minHeight|width|height)\s*=\s*['"](?:44|52)px['"])/;
  for (const [file, text] of SOURCES) expect(text, file).not.toMatch(sizing);
});
