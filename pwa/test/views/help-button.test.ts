// @vitest-environment jsdom
/** Geometry is measured by the device story
 *  `stories-help.test.ts`. */
import { test, expect } from 'vitest';
import { readFileSync } from 'node:fs';
import path from 'node:path';
import { helpButton, helpRow, pruneUnfolded, el } from '../../src/views/parts.js';
import { renderCompactSheet } from '../../src/views/compact-sheet.js';
import { drawModelSheet } from '../../src/views/model-sheet.js';
import { renderForgetConfirmation } from '../../src/views/list.js';
import { renderBulkRemovalControls } from '../../src/views/bulk-removal.js';
import type { Handlers, ModelRow } from '../../src/views/types.js';

const APP_CSS = readFileSync(path.join(__dirname, '../../public/app.css'), 'utf8');

// Mutation: drop "About " from the spoken name; the label is the bare word.
test('the ring is spoken as "About <thing>" and its text starts closed', () => {
  const help = helpButton({ about: 'Coordinator', text: 'x' });
  expect(help.button.textContent).toBe('?');
  expect(help.button.type).toBe('button');
  expect(help.button.getAttribute('aria-label')).toBe('About Coordinator');
  expect(help.button.getAttribute('aria-expanded')).toBe('false');
  expect(help.button.getAttribute('aria-controls')).toBe(help.text.id);
  expect(help.text.hidden).toBe(true);
  help.button.click();
  expect(help.button.getAttribute('aria-expanded')).toBe('true');
  expect(help.text.hidden).toBe(false);
  help.set(false);
  expect(help.text.hidden).toBe(true);
});

// Sheets are rebuilt on every render. Mutation: start every ring closed
// (ignore `helpOpen`); the rebuilt sheet's text is hidden.
test('an open ? stays open when its sheet is rebuilt, and is forgotten once the sheet goes', () => {
  const root = document.createElement('div');
  const row: ModelRow = { id: 'm1', state: 'running', last_activity: 0, harness: 'claude-code' };
  const h = { onCompact: () => {}, onCloseCompact: () => {} };
  root.appendChild(renderCompactSheet({ modelId: 'm1', row }, h));
  (root.querySelector('button[data-help="Context"]') as HTMLButtonElement).click();
  root.replaceChildren(renderCompactSheet({ modelId: 'm1', row, status: { state: 'pending' } }, h));
  pruneUnfolded(root);
  expect((root.querySelector('[data-help-text="Context"]') as HTMLElement).hidden).toBe(false);
  root.replaceChildren();
  pruneUnfolded(root);
  root.appendChild(renderCompactSheet({ modelId: 'm1', row }, h));
  expect((root.querySelector('[data-help-text="Context"]') as HTMLElement).hidden).toBe(true);
});

test('a ? row ends with its ring, after what it explains', () => {
  const head = el('h3', {}, 'Heading');
  const help = helpButton({ about: 'Heading', text: 'x' });
  const row = helpRow(head, help);
  expect(Array.from(row.children)).toEqual([head, help.button]);
});

// One design: the Settings ring. Mutation: leave `.launch-help` in app.css.
test('the stylesheet has one ? style, a 22px ring in a 44px target', () => {
  expect(APP_CSS).not.toMatch(/\.launch-help|\.setting-help/);
  expect(APP_CSS).toMatch(/\.help-btn\{[^}]*width:44px;height:44px;/);
  expect(APP_CSS).toMatch(/\.help-btn::after\{[^}]*width:22px;height:22px;/);
});

// Mutation: put "Keep it" back on the remove sheet; the words
// differ.
test('the three sheets are dismissed with the same word as the bulk panel', () => {
  const row: ModelRow = { id: 'm1', state: 'stopped', last_activity: 0, harness: 'claude-code', dir: '/w/a' };
  const words = [
    renderForgetConfirmation(row, { onConfirmForget: () => {}, onForget: () => {} } as unknown as Handlers)
      .querySelector('[data-confirm-no]'),
    renderCompactSheet({ modelId: 'm1', row }, { onCloseCompact: () => {} })
      .querySelector('[data-compact-no]'),
    drawModelSheet(document.createElement('div'), { modelId: 'm1', row }, { onSetHarnessModel: () => {}, onCloseModelPicker: () => {} })
      .querySelector('[data-model-sheet-no]'),
  ].map((b) => b!.textContent);
  const bulk = renderBulkRemovalControls({ kind: 'all' }, [], [],
    { active: true, scope: { kind: 'all' }, selected: new Set(), confirming: true, outcomes: new Map() },
    {} as Handlers);
  words.push(bulk.querySelector('[data-bulk-cancel]')!.textContent);
  expect(new Set(words).size).toBe(1);
});
