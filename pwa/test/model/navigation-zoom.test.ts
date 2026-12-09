import { expect, test } from 'vitest';
import { initialNavigation, openFile, appOpenSent, appReady, pageZoomAllowed, fileBack, showRendered, editorWindow, appRefused, appBoundaryRefused, appUnanswered } from '../../src/model/navigation.js';

const path = 'page.html';
const opened = () => appOpenSent(openFile(initialNavigation, 'm', path, { kind: 'chat' }, { screen: 's' }).state, 's', 'n');
const ready = (manifest?: boolean) => appReady(opened(), { kind: 'app-ready', modelId: 'm', path, nonce: 'n', name: 'page', origin: 'https://example.com', started: true, ...(manifest === undefined ? {} : { manifest }) }).state;

test("a simple page's frame allows zoom once its answer says manifest false", () => {
  expect(pageZoomAllowed(ready(false))).toBe(true);
}); // mutation: return false
test('before the answer the screen is locked', () => {
  const s = opened();
  expect(pageZoomAllowed({ ...s, app: { ...s.app!, origin: 'https://example.com' } })).toBe(false);
}); // mutation: manifest !== true
test('an app governed by tunel-app.toml never allows zoom', () => {
  expect(pageZoomAllowed(ready(true))).toBe(false);
  expect(ready(true).app?.manifest).toBe(true);
}); // mutation: store false for every answer
test('an answer without manifest keeps the screen locked', () => {
  const s = appReady(ready(false), { kind: 'app-ready', modelId: 'm', path, nonce: 'n', name: 'page', origin: 'https://example.com', started: false }).state;
  expect(s.app?.manifest).toBeUndefined();
  expect(pageZoomAllowed(s)).toBe(false);
}); // mutation: retain old manifest
test('the Source editor and the Source reader lock it', () => {
  const s = ready(false);
  const editor = showRendered(s, false).state;
  expect(editor.editor).toBeDefined();
  expect(pageZoomAllowed(editor)).toBe(false);
  const reader = editorWindow(editor, { kind: 'file-window', modelId: 'm', path, total: 100000000, offset: 0, length: 1, text: 'x' }).state;
  expect(reader.app?.source).toBeDefined();
  expect(pageZoomAllowed(reader)).toBe(false);
}); // mutations: ignore editor; ignore source
test('a refusal, a boundary refusal or no answer locks it', () => {
  const s = ready(false);
  expect(pageZoomAllowed(appRefused(s, { kind: 'app-refused', modelId: 'm', path, nonce: 'n', reason: 'not-ready' }).state)).toBe(false);
  expect(pageZoomAllowed(appBoundaryRefused(s, { kind: 'app-refused-boundary', modelId: 'm', path, nonce: 'n', reason: 'stale' }).state)).toBe(false);
  expect(pageZoomAllowed(appUnanswered(s, { kind: 'app-unanswered', modelId: 'm', path, nonce: 'n' }).state)).toBe(false);
}); // mutations: ignore refused; ignore boundary; ignore unanswered
test('leaving the page locks it', () => {
  const t = fileBack(ready(false));
  expect(t.effects.some(e => e.kind === 'send-close-app')).toBe(true);
  expect(pageZoomAllowed(t.state)).toBe(false);
}); // mutation: keep app on Back
test('every other screen is locked', () => {
  expect(pageZoomAllowed(initialNavigation)).toBe(false);
  expect(pageZoomAllowed({ ...ready(false), app: { ...ready(false).app!, origin: undefined } })).toBe(false);
}); // mutation: allow when app is absent
