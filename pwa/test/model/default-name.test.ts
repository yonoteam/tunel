// The phone's prediction of the name the server gives a launch that names
// none. It mirrors the server's allocator (`default_resident_name` in
// `crates/tunel-cp/src/registry.rs`, pinned by `a_default_name_is_*` in
// `crates/tunel-cp/tests/registry.rs`); these cases are the same ones.
import { test, expect } from 'vitest';
import {
  predictDefaultName, predictLaunchName, MAX_RESIDENT_NAME_CHARS,
} from '../../src/model/default-name.js';
import type { ActivityRow } from '../../src/model/types.js';

test('the folder name, then the lowest number from 2 that nobody holds', () => {
  expect(predictDefaultName('tunel', [])).toBe('tunel');
  expect(predictDefaultName('tunel', ['tunel'])).toBe('tunel 2');
  expect(predictDefaultName('tunel', ['tunel', 'tunel 2'])).toBe('tunel 3');
});

test('a freed number is handed out again before a higher one', () => {
  expect(predictDefaultName('tunel', ['tunel', 'tunel 3'])).toBe('tunel 2');
});

test('names that merely resemble the pattern do not count', () => {
  expect(predictDefaultName('tunel', ['tunel 2'])).toBe('tunel');
  expect(predictDefaultName('tunel', ['tunel', 'tunel2', 'Tunel 2'])).toBe('tunel 2');
});

test('the folder name gives way to the number, never the other way round', () => {
  const long = 'é'.repeat(MAX_RESIDENT_NAME_CHARS + 10);
  const first = predictDefaultName(long, []);
  expect(first).toBe('é'.repeat(MAX_RESIDENT_NAME_CHARS));
  const second = predictDefaultName(long, [first!]);
  expect(second).toBe(`${'é'.repeat(MAX_RESIDENT_NAME_CHARS - 2)} 2`);
  expect([...second!].length).toBe(MAX_RESIDENT_NAME_CHARS);
});

test('characters are counted as the server counts them, not as UTF-16 units', () => {
  const astral = '😀'.repeat(MAX_RESIDENT_NAME_CHARS);
  expect(predictDefaultName(astral, [])).toBe(astral);
});

test('a clip that lands after a space does not leave one before the number', () => {
  const base = `${'a'.repeat(MAX_RESIDENT_NAME_CHARS - 3)} bcd`;
  const held = predictDefaultName(base, [])!;
  expect(held).toBe(base.slice(0, MAX_RESIDENT_NAME_CHARS));
  // Room for the folder part is max - 2; that cut ends right after the space.
  expect(predictDefaultName(base, [held])).toBe(`${'a'.repeat(MAX_RESIDENT_NAME_CHARS - 3)} 2`);
});

test('a folder with no usable name of its own predicts nothing', () => {
  expect(predictDefaultName('', [])).toBeUndefined();
  expect(predictDefaultName('   ', [])).toBeUndefined();
  expect(predictDefaultName('  pad  ', ['pad'])).toBe('pad 2');
});

function row(name: string, fields: Partial<ActivityRow> = {}): ActivityRow {
  return {
    id: `id-${name}`, name, state: 'stopped', harness: 'claude', dir: '/p',
    workspace_id: 'w', workspace_label: 'w', origin: 'operator',
    execution_kind: 'independent', capabilities: { coordinator: false },
    ...fields,
  } as ActivityRow;
}

test('a launch path predicts from its last segment against every name the phone knows', () => {
  expect(predictLaunchName('/home/op/proj/', [row('proj')])).toBe('proj 2');
  // The server's allocator counts every record's name, a sub-agent's too.
  expect(predictLaunchName('/home/op/proj', [row('proj', { execution_kind: 'native' })])).toBe('proj 2');
  expect(predictLaunchName('/', [])).toBeUndefined();
});
