import { expect, test } from 'vitest';
import { versionLabel } from '../../src/model/version.js';

test('a release shows the version beside its build id', () => {
  expect(versionLabel('0.1.0', true, 'tunel-shell-7879ecec16e8')).toBe('0.1.0 · tunel-shell-7879ecec16e8');
});

test('a development build joins the workspace version and build id', () => {
  expect(versionLabel('0.1.0', false, 'tunel-shell-7879ecec16e8')).toBe('0.1.0+tunel-shell-7879ecec16e8');
});

test('a release candidate keeps its suffix beside its build id', () => {
  expect(versionLabel('0.1.0-rc.1', true, 'tunel-shell-ab')).toBe('0.1.0-rc.1 · tunel-shell-ab');
});
