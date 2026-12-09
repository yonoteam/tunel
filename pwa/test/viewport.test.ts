// @vitest-environment jsdom
import { readFileSync } from 'node:fs';
import { expect, test } from 'vitest';
import { applyViewport, VIEWPORT_LOCKED, VIEWPORT_ZOOMABLE } from '../src/viewport.js';

test('index.html ships the locked viewport', () => {
  expect(readFileSync('public/index.html', 'utf8')).toContain(`<meta name="viewport" content="${VIEWPORT_LOCKED}" />`);
}); // mutation: change meta content
test('applyViewport drops and restores maximum-scale and leaves an equal value alone', () => {
  const doc = document.implementation.createHTMLDocument();
  doc.head.innerHTML = `<meta name="viewport" content="${VIEWPORT_LOCKED}" />`;
  const meta = doc.querySelector('meta[name=viewport]')!;
  const observer = new MutationObserver(() => {});
  observer.observe(meta, { attributes: true });
  applyViewport(doc, true);
  expect(meta.getAttribute('content')).toBe(VIEWPORT_ZOOMABLE);
  expect(observer.takeRecords()).toHaveLength(1);
  applyViewport(doc, true);
  expect(observer.takeRecords()).toHaveLength(0);
  applyViewport(doc, false);
  expect(meta.getAttribute('content')).toBe(VIEWPORT_LOCKED);
  expect(observer.takeRecords()).toHaveLength(1);
  observer.disconnect();
}); // mutation: always write
