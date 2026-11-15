// @vitest-environment jsdom
import { test, expect, vi, beforeEach } from 'vitest';
import { readFileSync } from 'node:fs';
import path from 'node:path';
import * as browseModule from '../../src/views/browse.js';
import { renderBrowser, crumbsFor, validateFolderName, validateResidentName } from '../../src/views/browse.js';
import { registeredNames } from '../../src/model/default-name.js';
import type { ActivityRow } from '../../src/model/types.js';

const APP_CSS = readFileSync(path.join(__dirname, '../../public/app.css'), 'utf8');

const h = {
  onOpenModel: vi.fn(), onBack: vi.fn(), onSend: vi.fn(), onStop: vi.fn(),
  onExpandGap: vi.fn(), onSetNotify: vi.fn(),
  onOpenBrowser: vi.fn(), onBrowse: vi.fn(), onLaunch: vi.fn(), onCloseBrowser: vi.fn(), onResume: vi.fn(),
  onToggleEdit: vi.fn(), onConfirmForget: vi.fn(), onForget: vi.fn(), onApproval: vi.fn(),
  onDraftChanged: vi.fn(),
};
beforeEach(() => { for (const f of Object.values(h)) (f as ReturnType<typeof vi.fn>).mockClear(); });

test('crumbs run from the root to here', () => {
  expect(crumbsFor('/home/op/Programs/my_projects', '/home/op')).toEqual([
    { label: '~', path: '/home/op' },
    { label: 'Programs', path: '/home/op/Programs' },
    { label: 'my_projects', path: '/home/op/Programs/my_projects' },
  ]);
});

test('the root alone is a single crumb', () => {
  expect(crumbsFor('/home/op', '/home/op')).toEqual([{ label: '~', path: '/home/op' }]);
});

test('does not treat a sibling with a shared character prefix as living under the root', () => {
  // `/home/opatt` is not inside `/home/op`. A string prefix says it is, and
  // the trail it then builds is tappable and points at directories that do
  // not exist.
  expect(crumbsFor('/home/opatt/x', '/home/op')).toEqual([
    { label: '/home/opatt/x', path: '/home/opatt/x' },
  ]);
});

test('a root of / does not double the leading slash in any crumb', () => {
  const crumbs = crumbsFor('/home/op/Programs', '/');
  expect(crumbs).toEqual([
    { label: '~', path: '/' },
    { label: 'home', path: '/home' },
    { label: 'op', path: '/home/op' },
    { label: 'Programs', path: '/home/op/Programs' },
  ]);
  for (const c of crumbs) expect(c.path).not.toMatch(/\/\//);
});

test('tapping a crumb browses straight to it, not one level at a time', () => {
  const root = document.createElement('div');
  renderBrowser(root, {
    path: '/home/op/Programs/my_projects', parent: '/home/op/Programs', root: '/home/op',
    entries: [],
  } as never, h);
  const crumbs = Array.from(root.querySelectorAll('[data-crumb]')) as HTMLElement[];
  expect(crumbs).toHaveLength(3);
  crumbs[0]!.click();
  expect(h.onBrowse).toHaveBeenCalledWith('/home/op');
});

test('browser Back names its workspace landing destination', () => {
  const root = document.createElement('div');
  renderBrowser(root, view as never, h, NOW);
  expect(root.querySelector('[data-close-browser]')?.textContent).toBe('‹ Workspaces');
});

test('tapping a middle crumb jumps straight to it, not through the ones between', () => {
  const root = document.createElement('div');
  renderBrowser(root, {
    path: '/home/op/Programs/my_projects', parent: '/home/op/Programs', root: '/home/op',
    entries: [],
  } as never, h);
  const crumbs = Array.from(root.querySelectorAll('[data-crumb]')) as HTMLElement[];
  expect(crumbs).toHaveLength(3);
  crumbs[1]!.click(); // 'Programs' — the one crumb that is neither the root nor here
  expect(h.onBrowse).toHaveBeenCalledWith('/home/op/Programs');
});

test('the crumb for here is marked and does not re-navigate', () => {
  const root = document.createElement('div');
  renderBrowser(root, {
    path: '/home/op/Programs', parent: '/home/op', root: '/home/op', entries: [],
  } as never, h);
  const here = root.querySelector('[data-crumb][aria-current="page"]') as HTMLElement;
  expect(here.textContent).toBe('Programs');
  here.click();
  expect(h.onBrowse).not.toHaveBeenCalled();
});

const NOW = 1_700_000_000_000;
const view = {
  path: '/home/op/Programs/my_projects', parent: '/home/op/Programs', root: '/home/op',
  entries: [
    { name: 'tunel', sessions: 1, modified: NOW - 240_000 },
    { name: 'archive', sessions: 0, modified: NOW - 180 * 86_400_000 },
  ],
};
function fillResidentName(root: HTMLElement, name = 'Resident'): HTMLInputElement {
  const input = root.querySelector('[data-resident-name]') as HTMLInputElement;
  input.value = name;
  input.dispatchEvent(new Event('input'));
  return input;
}
function chooseHarness(root: HTMLElement, harness: 'claude-code' | 'codex' = 'claude-code'): void {
  const input = root.querySelector(`[data-harness="${harness}"]`) as HTMLInputElement;
  input.click();
  // jsdom toggles the radio but does not always emit the browser's change
  // event for detached fixture roots; model the native event the device emits.
  input.dispatchEvent(new Event('change'));
}

test('a folder row says when it changed and who is in it', () => {
  const root = document.createElement('div');
  renderBrowser(root, view as never, h, NOW);
  const row = root.querySelector('[data-dir="tunel"]') as HTMLElement;
  expect(row.textContent).toContain('4 minutes ago');
  expect(row.textContent).toContain('1 session');
  const quiet = root.querySelector('[data-dir="archive"]') as HTMLElement;
  expect(quiet.textContent).toContain('180 days ago');
  expect(quiet.textContent).not.toContain('session');
});

test('a directory the server could not stat says nothing about when it changed', () => {
  const root = document.createElement('div');
  // The server sends modified:0 when a stat fails (an unstattable symlink, a
  // permission problem) — a real Unix timestamp of 0 would print as roughly
  // 1970, a plainly false claim, so the row omits the phrase entirely.
  renderBrowser(root, { ...view, entries: [{ name: 'unstattable', sessions: 0, modified: 0 }] } as never, h, NOW);
  const row = root.querySelector('[data-dir="unstattable"]') as HTMLElement;
  expect(row.textContent).not.toContain('ago');
  expect(row.textContent).not.toContain('changed');
});

test('an occupied but unstattable directory still shows the session count, with no dangling separator', () => {
  const root = document.createElement('div');
  renderBrowser(root, { ...view, entries: [{ name: 'busy', sessions: 2, modified: 0 }] } as never, h, NOW);
  const row = root.querySelector('[data-dir="busy"]') as HTMLElement;
  expect(row.textContent).toContain('2 sessions');
  expect(row.textContent).not.toContain('changed');
  expect(row.querySelector('.sep')).toBeNull();
});

test('an occupied folder is still a place you can navigate into', () => {
  const root = document.createElement('div');
  renderBrowser(root, view as never, h, NOW);
  (root.querySelector('[data-dir="tunel"] .rowhit') as HTMLElement).click();
  expect(h.onBrowse).toHaveBeenCalledWith('/home/op/Programs/my_projects/tunel');
});

test('an occupied workspace says so once and still allows a launch', () => {
  const root = document.createElement('div');
  renderBrowser(root, { ...view, path: '/home/op/Programs/my_projects/tunel',
    here_sessions: 1, occupied_workspace: true, entries: [] } as never, h, NOW);
  const warn = root.querySelector('[data-occupied-warning]') as HTMLElement;
  expect(warn.textContent).toContain('already has a resident');
  expect(warn.textContent).not.toContain('will not prevent overwrites');
  expect(warn.querySelector('em')?.textContent).toBe('This workspace already has a resident.');
  expect(warn.querySelector('strong')).toBeNull();
  expect(root.querySelector('[data-launch-consent]')).toBeNull();
  expect(root.querySelector('[data-launch-here]')).not.toBeNull();
});

// A refused control replaced by nothing at all is its own defect. Stopping the
// resident and handing it off both live on the session's own screen, so that
// screen is what the banner has to offer.
test('an occupied folder offers the session that holds it', () => {
  const root = document.createElement('div');
  const opened: string[] = [];
  renderBrowser(root, { ...view, path: '/home/op/Programs/my_projects/tunel',
    here_sessions: 1, occupant: 'tunel-2f3a', entries: [] } as never,
  { ...h, onOpenModel: (id: string) => opened.push(id) }, NOW);
  const open = root.querySelector('[data-open-occupant]') as HTMLElement;
  // A banner's action, not a full-width button. `btn--wide` is width:100%, and
  // as a flex sibling of the text it claimed the whole row and wrapped the
  // sentence into a 536px-tall column that pushed the listing off the screen.
  expect(open.classList.contains('b-act')).toBe(true);
  expect(open.classList.contains('btn--wide')).toBe(false);
  expect(APP_CSS).toMatch(/\.banner \.b-act\s*\{/);
  open.click();
  expect(opened).toEqual(['tunel-2f3a']);
});

// The occupant is matched by directory against the session list, so a path the
// server and the rows spell differently leaves it unknown. The folder is still
// occupied and the launch would still be refused: what goes is the button, not
// the explanation — a control that opens nothing is worse than a sentence.
test('an occupied folder whose resident cannot be named still says so', () => {
  const root = document.createElement('div');
  renderBrowser(root, { ...view, path: '/home/op/Programs/my_projects/tunel',
    here_sessions: 1, entries: [] } as never, h, NOW);
  expect(root.querySelector('[data-occupied-warning]')).toBeTruthy();
  expect(root.querySelector('[data-open-occupant]')).toBeNull();
  expect(root.querySelector('[data-launch-here]')).not.toBeNull();
});

test('the unoccupied case keeps the confident accent button', () => {
  const root = document.createElement('div');
  renderBrowser(root, { ...view, here_sessions: 0 } as never, h, NOW);
  const start = root.querySelector('[data-launch-here]') as HTMLElement;
  expect(start.classList.contains('btn--accent')).toBe(true);
  expect(start.classList.contains('btn--warn-outline')).toBe(false);
  expect(start.textContent).toBe('Launch here');
});

test('a folder name is judged before the button can be pressed', () => {
  expect(validateFolderName('', ['tunel'])).toMatchObject({ ok: false });
  expect(validateFolderName('tunel', ['tunel'])).toMatchObject({ ok: false });
  expect(validateFolderName('tunel', ['tunel']).hint).toContain('already exists');
  expect(validateFolderName('a/b', [])).toMatchObject({ ok: false });
  expect(validateFolderName('a/b', []).hint).toContain('/');
  expect(validateFolderName('..', [])).toMatchObject({ ok: false });
  expect(validateFolderName('new_project', ['tunel'])).toMatchObject({ ok: true });
  expect(validateResidentName('', [])).toMatchObject({ ok: true, hint: '' });
  expect(validateResidentName('Build', ['Build'])).toMatchObject({ ok: false });
  expect(validateResidentName('Release lead', ['Build'])).toMatchObject({ ok: true });
  expect(validateResidentName('x'.repeat(81), [])).toMatchObject({ ok: false });
});

test('the named resident-name ceiling governs the field and client validation', () => {
  const limit = (browseModule as unknown as { MAX_RESIDENT_NAME_LENGTH?: number }).MAX_RESIDENT_NAME_LENGTH;
  expect(limit).toBe(80);
  const root = document.createElement('div');
  renderBrowser(root, view as never, h, NOW);
  const input = root.querySelector('[data-resident-name]') as HTMLInputElement;
  expect(input.maxLength).toBe(2 * limit!);
  expect(validateResidentName('x'.repeat(limit!), []).ok).toBe(true);
  expect(validateResidentName('x'.repeat(limit! + 1), []).ok).toBe(false);
});

test('resident names count supplementary characters as Unicode scalars, not UTF-16 units', () => {
  const limit = browseModule.MAX_RESIDENT_NAME_LENGTH;
  const emojiName = '😀'.repeat(limit);
  expect([...emojiName]).toHaveLength(limit);
  expect(validateResidentName(emojiName, []).ok).toBe(true);

  const root = document.createElement('div');
  renderBrowser(root, view as never, h, NOW);
  const input = root.querySelector('[data-resident-name]') as HTMLInputElement;
  expect(input.maxLength).toBeGreaterThanOrEqual(2 * limit);
});

test.each([
  ['lone high surrogate', '\uD800'],
  ['lone low surrogate', '\uDC00'],
])('resident names reject a %s as invalid Unicode', (_label, surrogate) => {
  const result = validateResidentName('Build' + surrogate, []);
  expect(result).toMatchObject({ ok: false });
  expect(result.hint).toBe('That name has an invalid character.');
});

test('the create button is dead until the name is usable, and says why', () => {
  const root = document.createElement('div');
  renderBrowser(root, view as never, h, NOW);
  fillResidentName(root);
  const input = root.querySelector('[data-new-dir]') as HTMLInputElement;
  const btn = root.querySelector('[data-create-launch]') as HTMLButtonElement;
  const hint = root.querySelector('[data-new-dir-hint]') as HTMLElement;

  expect(btn.disabled).toBe(true);

  input.value = 'tunel';
  input.dispatchEvent(new Event('input'));
  expect(btn.disabled).toBe(true);
  expect(hint.textContent).toContain('already exists');

  input.value = 'new_project';
  input.dispatchEvent(new Event('input'));
  expect(btn.disabled).toBe(true); // the required harness has not been chosen yet
  expect(hint.textContent).toBe('');
  chooseHarness(root);
  expect(btn.disabled).toBe(false);

  // The final action uses the choices already visible in the form.
  btn.click();
  expect(h.onLaunch).toHaveBeenCalledWith('/home/op/Programs/my_projects/new_project', true, 'claude-code', 'Resident', false);
});

test('the new-folder hint is colour-coded, not just worded', () => {
  const root = document.createElement('div');
  renderBrowser(root, view as never, h, NOW);
  fillResidentName(root);
  const input = root.querySelector('[data-new-dir]') as HTMLInputElement;
  const hint = root.querySelector('[data-new-dir-hint]') as HTMLElement;

  // Nothing typed: neither colour, since nothing has been judged yet.
  expect(hint.classList.contains('is-halt')).toBe(false);
  expect(hint.classList.contains('is-live')).toBe(false);

  input.value = 'tunel';
  input.dispatchEvent(new Event('input'));
  expect(hint.classList.contains('is-halt')).toBe(true);
  expect(hint.classList.contains('is-live')).toBe(false);

  input.value = 'new_project';
  input.dispatchEvent(new Event('input'));
  expect(hint.textContent).toBe('');
  expect(hint.classList.contains('is-live')).toBe(false);
  expect(hint.classList.contains('is-halt')).toBe(false);

  expect(APP_CSS).toMatch(/\.hint\.is-halt\s*\{/);
  expect(APP_CSS).toMatch(/\.hint\.is-live\s*\{/);
});

test('typing a name does not lose it when a listing arrives', () => {
  const root = document.createElement('div');
  document.body.appendChild(root);
  renderBrowser(root, view as never, h, NOW);
  fillResidentName(root);
  const input = root.querySelector('[data-new-dir]') as HTMLInputElement;
  input.value = 'half_typed';
  input.dispatchEvent(new Event('input'));
  input.focus();
  chooseHarness(root);

  renderBrowser(root, { ...view, entries: [...view.entries,
    { name: 'late', sessions: 0, modified: NOW }] } as never, h, NOW);

  const after = root.querySelector('[data-new-dir]') as HTMLInputElement;
  expect(after).toBe(input);
  expect(after.value).toBe('half_typed');
  expect(document.activeElement).toBe(after);
  // and the validation state survived with it
  expect((root.querySelector('[data-create-launch]') as HTMLButtonElement).disabled).toBe(false);
});

// ---------- the ordered launch composition ----------

test('the final launch action stays disabled until name and harness are selected', () => {
  const root = document.createElement('div');
  renderBrowser(root, { ...view, here_sessions: 0 } as never, h, NOW);
  fillResidentName(root);
  const launch = root.querySelector('[data-launch-here]') as HTMLButtonElement;
  expect(launch.disabled).toBe(true);
  launch.click();
  expect(h.onLaunch).not.toHaveBeenCalled();
  expect(root.querySelector('[data-harness-sheet]')).toBeNull();
  chooseHarness(root, 'codex');
  expect(launch.disabled).toBe(false);
  launch.click();
  expect(h.onLaunch).toHaveBeenCalledExactlyOnceWith(
    '/home/op/Programs/my_projects', false, 'codex', 'Resident', false,
  );
});

test('harness and folder inputs remain mounted while choices are selected', () => {
  const root = document.createElement('div');
  document.body.appendChild(root);
  renderBrowser(root, view as never, h, NOW);
  fillResidentName(root);
  const folder = root.querySelector('[data-new-dir]') as HTMLInputElement;
  folder.value = 'new-project';
  folder.dispatchEvent(new Event('input'));
  const resident = root.querySelector('[data-resident-name]') as HTMLInputElement;
  chooseHarness(root, 'codex');
  folder.focus();
  renderBrowser(root, { ...view, entries: [...view.entries, { name: 'late', sessions: 0, modified: NOW }] } as never, h, NOW);
  expect(root.querySelector('[data-new-dir]')).toBe(folder);
  expect(root.querySelector('[data-resident-name]')).toBe(resident);
  expect(folder.value).toBe('new-project');
  expect(document.activeElement).toBe(folder);
  expect((root.querySelector('[data-harness="codex"]') as HTMLInputElement).checked).toBe(true);
});

test('create-and-launch carries the typed name and the chosen harness', () => {
  const root = document.createElement('div');
  renderBrowser(root, view as never, h, NOW);
  fillResidentName(root, 'Release lead');
  const field = root.querySelector('[data-new-dir]') as HTMLInputElement;
  field.value = 'new-project';
  field.dispatchEvent(new Event('input'));
  chooseHarness(root, 'claude-code');
  (root.querySelector('[data-create-launch]') as HTMLButtonElement).click();
  expect(h.onLaunch).toHaveBeenCalledTimes(1);
  expect(h.onLaunch).toHaveBeenCalledWith('/home/op/Programs/my_projects/new-project', true, 'claude-code', 'Release lead', false);
});

test('the launch composition is present without a modal chooser', () => {
  const root = document.createElement('div');
  renderBrowser(root, { ...view, here_sessions: 0 } as never, h, NOW);
  expect(root.querySelector('[data-launch-here]')).not.toBeNull();
  expect(root.querySelector('[data-launch-options]')).not.toBeNull();
  expect(root.querySelector('[data-harness="claude-code"]')).not.toBeNull();
  expect(root.querySelector('[data-harness="codex"]')).not.toBeNull();
  expect(root.querySelector('[data-harness-sheet]')).toBeNull();
});

test('selected launch choices survive the re-render a heartbeat causes', () => {
  // This view re-renders on every frame the control plane sends. A sheet that
  // is view-local state and not model state is exactly the kind that vanishes
  // under the operator's thumb between deciding and tapping.
  const root = document.createElement('div');
  document.body.appendChild(root);
  renderBrowser(root, { ...view, here_sessions: 0 } as never, h, NOW);
  fillResidentName(root);
  const coordinator = root.querySelector('[data-coordinator]') as HTMLInputElement;
  coordinator.checked = true;
  coordinator.dispatchEvent(new Event('change'));
  chooseHarness(root, 'codex');
  coordinator.focus();

  renderBrowser(root, { ...view, here_sessions: 0, entries: [...view.entries,
    { name: 'late', sessions: 0, modified: NOW }] } as never, h, NOW);

  expect(document.activeElement).toBe(coordinator);
  expect((root.querySelector('[data-harness="codex"]') as HTMLInputElement).checked).toBe(true);
  (root.querySelector('[data-launch-here]') as HTMLButtonElement).click();
  expect(h.onLaunch).toHaveBeenCalledWith('/home/op/Programs/my_projects', false, 'codex', 'Resident', true);
});

test('a workspace that becomes occupied shows the note and leaves the launch ready', () => {
  const root = document.createElement('div');
  renderBrowser(root, { ...view, here_sessions: 0 } as never, h, NOW);
  fillResidentName(root, 'Review');
  chooseHarness(root, 'codex');
  expect((root.querySelector('[data-launch-here]') as HTMLButtonElement).disabled).toBe(false);

  renderBrowser(root, { ...view, here_sessions: 1, occupied_workspace: true, occupant: 'tunel-2f3a' } as never, h, NOW);
  expect(root.querySelector('[data-occupied-warning]')).not.toBeNull();
  expect(root.querySelector('[data-launch-consent]')).toBeNull();
  expect((root.querySelector('[data-launch-here]') as HTMLButtonElement).disabled).toBe(false);
});

test('launch choices name the resident harnesses in the composition', () => {
  const root = document.createElement('div');
  renderBrowser(root, { ...view, here_sessions: 0 } as never, h, NOW);
  const claude = root.querySelector('[data-harness="claude-code"]') as HTMLInputElement;
  const codex = root.querySelector('[data-harness="codex"]') as HTMLInputElement;
  expect(claude.closest('label')?.textContent).toContain('Claude Code');
  expect(codex.closest('label')?.textContent).toContain('Codex');
});

test('a typed name must be unique, and the launch submits the visible coordinator choice', () => {
  const root = document.createElement('div');
  renderBrowser(root, {
    ...view, here_sessions: 0, resident_names: ['Build', 'Docs'], occupied_workspace: false,
  } as never, h, NOW);
  const name = root.querySelector('[data-resident-name]') as HTMLInputElement | null;
  expect(name).not.toBeNull();
  expect(name!.required).toBe(false);
  expect(root.querySelector('[data-create-launch]')?.hasAttribute('disabled')).toBe(true);

  name!.value = 'Build';
  name!.dispatchEvent(new Event('input'));
  expect(root.querySelector('[data-resident-name-hint]')?.textContent).toContain('already used');
  expect((root.querySelector('[data-launch-here]') as HTMLButtonElement).disabled).toBe(true);

  name!.value = 'Release lead';
  name!.dispatchEvent(new Event('input'));
  chooseHarness(root, 'claude-code');
  const launch = root.querySelector('[data-launch-here]') as HTMLButtonElement;
  expect(launch.disabled).toBe(false);
  const coordinator = root.querySelector('[data-coordinator]') as HTMLInputElement;
  expect(coordinator.closest('label')?.textContent).toContain('Coordinator');
  coordinator.checked = true;
  coordinator.dispatchEvent(new Event('change'));
  launch.click();
  expect(h.onLaunch).toHaveBeenCalledWith(
    '/home/op/Programs/my_projects', false, 'claude-code', 'Release lead', true,
  );
});

test('Coordinator does not disable Claude as a resident harness', () => {
  const root = document.createElement('div');
  renderBrowser(root, {
    ...view, here_sessions: 0, occupied_workspace: false, resident_names: [],
  } as never, h, NOW);
  const name = root.querySelector('[data-resident-name]') as HTMLInputElement;
  name.value = 'Planner';
  name.dispatchEvent(new Event('input'));
  const claude = root.querySelector('[data-harness="claude-code"]') as HTMLInputElement;
  const codex = root.querySelector('[data-harness="codex"]') as HTMLInputElement;
  const coordinator = root.querySelector('[data-coordinator]') as HTMLInputElement;
  coordinator.checked = true;
  coordinator.dispatchEvent(new Event('change'));
  chooseHarness(root, 'claude-code');
  expect(claude.checked).toBe(true);
  expect(codex.disabled).toBe(false);
  (root.querySelector('[data-launch-here]') as HTMLButtonElement).click();
  expect(h.onLaunch).toHaveBeenCalledWith(
    '/home/op/Programs/my_projects', false, 'claude-code', 'Planner', true,
  );
});

test('a second top-level resident in the same workspace launches without a consent tick', () => {
  const root = document.createElement('div');
  renderBrowser(root, {
    ...view, path: '/home/op/Programs/my_projects/tunel', here_sessions: 1,
    occupied_workspace: true, resident_names: ['Build'], entries: [],
  } as never, h, NOW);
  const name = root.querySelector('[data-resident-name]') as HTMLInputElement;
  name.value = 'Review';
  name.dispatchEvent(new Event('input'));
  chooseHarness(root, 'claude-code');
  const launch = root.querySelector('[data-launch-here]') as HTMLButtonElement;
  expect(launch.disabled).toBe(false);
  launch.click();
  expect(h.onLaunch).toHaveBeenCalledWith(
    '/home/op/Programs/my_projects/tunel', false, 'claude-code', 'Review', false,
  );
});

test('creating a new child inside an occupied workspace launches it there', () => {
  const root = document.createElement('div');
  renderBrowser(root, {
    ...view, path: '/home/op/Programs/my_projects/shared', here_sessions: 1,
    occupied_workspace: true, entries: [],
  } as never, h, NOW);
  fillResidentName(root, 'Review');
  const folder = root.querySelector('[data-new-dir]') as HTMLInputElement;
  folder.value = 'new-child';
  folder.dispatchEvent(new Event('input'));
  chooseHarness(root, 'codex');
  const create = root.querySelector('[data-create-launch]') as HTMLButtonElement;
  expect(create.disabled).toBe(false);
  create.click();
  expect(h.onLaunch).toHaveBeenCalledExactlyOnceWith(
    '/home/op/Programs/my_projects/shared/new-child', true, 'codex', 'Review', false,
  );
});

test('an occupancy change keeps the launch choices already made', () => {
  const root = document.createElement('div');
  const first = {
    ...view, path: '/home/op/Programs/my_projects/tunel', here_sessions: 1,
    occupied_workspace: true,
    resident_names: ['Build'], entries: [],
  };
  renderBrowser(root, first as never, h, NOW);
  fillResidentName(root, 'Review');
  chooseHarness(root, 'codex');

  renderBrowser(root, { ...first, here_sessions: 2, occupant: 'resident-b' } as never, h, NOW);
  expect((root.querySelector('[data-harness="codex"]') as HTMLInputElement).checked).toBe(true);
  expect((root.querySelector('[data-resident-name]') as HTMLInputElement).value).toBe('Review');
  expect((root.querySelector('[data-launch-here]') as HTMLButtonElement).disabled).toBe(false);
});

test('moving to another workspace clears the old name and harness', () => {
  const root = document.createElement('div');
  const first = {
    ...view, path: '/home/op/Programs/my_projects/tunel', here_sessions: 1,
    occupied_workspace: true,
    resident_names: ['Build'], entries: [],
  };
  renderBrowser(root, first as never, h, NOW);
  fillResidentName(root, 'Review');
  chooseHarness(root, 'claude-code');

  renderBrowser(root, {
    ...first, path: '/home/op/Programs/my_projects/other',
  } as never, h, NOW);
  expect((root.querySelector('[data-harness="claude-code"]') as HTMLInputElement).checked).toBe(false);
  expect((root.querySelector('[data-resident-name]') as HTMLInputElement).value).toBe('');
  expect((root.querySelector('[data-launch-here]') as HTMLButtonElement).disabled).toBe(true);
});

test('unoccupied directories launch without the shared-workspace note', () => {
  const root = document.createElement('div');
  renderBrowser(root, {
    ...view, here_sessions: 0, occupied_workspace: false, resident_names: [],
  } as never, h, NOW);
  fillResidentName(root, 'Review');
  chooseHarness(root, 'codex');
  expect(root.querySelector('[data-occupied-warning]')).toBeNull();
  (root.querySelector('[data-launch-here]') as HTMLButtonElement).click();
  expect(h.onLaunch).toHaveBeenCalledWith(
    '/home/op/Programs/my_projects', false, 'codex', 'Review', false,
  );
});

test('launch choices are visible before the final action and the action launches directly', () => {
  const root = document.createElement('div');
  renderBrowser(root, { ...view, here_sessions: 0, resident_names: [] } as never, h, NOW);

  const resident = root.querySelector('[data-resident-name]') as HTMLInputElement;
  const claude = root.querySelector('[data-harness="claude-code"]') as HTMLButtonElement;
  const codex = root.querySelector('[data-harness="codex"]') as HTMLButtonElement;
  const coordinator = root.querySelector('[data-coordinator]') as HTMLInputElement;
  const launch = root.querySelector('[data-launch-here]') as HTMLButtonElement;
  expect(root.querySelector('[data-harness-sheet]')).toBeNull();
  expect(resident.required).toBe(false);
  expect(root.textContent).toContain('Name (optional)');
  expect(claude).not.toBeNull();
  expect(codex).not.toBeNull();
  expect(launch.disabled).toBe(true);
  expect(root.querySelector('[data-launch-harness-hint]')?.textContent).toBe('Choose a harness.');

  resident.value = 'Release lead';
  resident.dispatchEvent(new Event('input'));
  chooseHarness(root, 'claude-code');
  expect(root.querySelector('[data-resident-name-hint]')?.textContent).toBe('');
  expect(root.querySelector('[data-launch-harness-hint]')?.textContent).toBe('');
  coordinator.checked = true;
  coordinator.dispatchEvent(new Event('change'));
  expect(claude.disabled).toBe(false);
  expect(codex.disabled).toBe(false);
  expect(launch.disabled).toBe(false);

  launch.click();
  expect(h.onLaunch).toHaveBeenCalledExactlyOnceWith(
    '/home/op/Programs/my_projects', false, 'claude-code', 'Release lead', true,
  );
  expect(root.querySelector('[data-harness-sheet]')).toBeNull();
});

test('valid resident and harness choices do not repeat values already visible in controls', () => {
  const root = document.createElement('div');
  renderBrowser(root, { ...view, here_sessions: 0, resident_names: [] } as never, h, NOW);
  const residentHint = root.querySelector('[data-resident-name-hint]') as HTMLElement;
  const harnessHint = root.querySelector('[data-launch-harness-hint]') as HTMLElement;
  const residentInput = root.querySelector('[data-resident-name]') as HTMLInputElement;
  const launch = root.querySelector('[data-launch-here]') as HTMLButtonElement;

  expect(residentHint.textContent).toBe('Leave empty to use “my_projects”.');
  expect(harnessHint.textContent).toBe('Choose a harness.');
  residentInput.value = 'x'.repeat(81);
  residentInput.dispatchEvent(new Event('input'));
  expect(residentHint.textContent).toContain('at most 80 characters');
  expect(launch.disabled).toBe(true);
  fillResidentName(root, 'Release lead');
  expect(residentHint.textContent).toBe('');
  expect(launch.disabled).toBe(true);

  chooseHarness(root, 'codex');
  expect(harnessHint.textContent).toBe('');
  expect(root.querySelector('[data-harness="codex"]')?.closest('label')?.textContent).toContain('Codex');
  expect(launch.disabled).toBe(false);
  expect(residentHint.textContent).not.toContain('Release lead');
  expect(harnessHint.textContent).not.toContain('Codex');
});

test('optional launch help opens accessibly without hiding name validation or the shared-workspace note', () => {
  const root = document.createElement('div');
  renderBrowser(root, {
    ...view, path: '/home/op/shared', here_sessions: 1, occupied_workspace: true,
    resident_names: ['Build'], entries: [],
  } as never, h, NOW);
  const launch = root.querySelector('[data-launch-here]') as HTMLButtonElement;
  const resident = root.querySelector('[data-resident-name]') as HTMLInputElement;
  const hint = root.querySelector('[data-resident-name-hint]') as HTMLElement;
  const helpButton = root.querySelector('[data-launch-help]') as HTMLButtonElement;
  const help = root.querySelector('[data-launch-help-content]') as HTMLElement;

  expect(launch.disabled).toBe(true);
  expect(hint.textContent).toBe('Leave empty to use “shared”.');
  expect(helpButton.getAttribute('aria-expanded')).toBe('false');
  expect(help.hidden).toBe(true);
  helpButton.click();
  expect(helpButton.getAttribute('aria-expanded')).toBe('true');
  expect(help.hidden).toBe(false);
  expect(root.querySelector('[data-occupied-warning]')?.textContent).toBe('This workspace already has a resident.');

  resident.value = 'Build';
  resident.dispatchEvent(new Event('input'));
  expect(hint.textContent).toContain('already used');
  expect(launch.disabled).toBe(true);
});

// The name is optional. An empty field is a launch the server names after its
// folder, and the placeholder and the hint say in advance what that name will
// be, predicted by the same rule the server allocates by.
const here = { ...view, path: '/home/op/Programs/my_projects/tunel', here_sessions: 0, entries: [] };
test.each([
  ['free', [] as string[], 'tunel'],
  ['taken', ['tunel', 'Build'], 'tunel 2'],
  ['gap', ['tunel', 'tunel 3'], 'tunel 2'],
  ['gap after the second', ['tunel', 'tunel 2', 'tunel 4'], 'tunel 3'],
])('an empty name field predicts the default when the folder name is %s', (_label, names, predicted) => {
  const root = document.createElement('div');
  renderBrowser(root, { ...here, resident_names: names } as never, h, NOW);
  const input = root.querySelector('[data-resident-name]') as HTMLInputElement;
  expect(input.placeholder).toBe(predicted);
  expect(input.required).toBe(false);
  expect(root.querySelector('.launch-field-label')?.textContent).toContain('Name (optional)');
  const hint = root.querySelector('[data-resident-name-hint]') as HTMLElement;
  expect(hint.textContent).toBe(`Leave empty to use “${predicted}”.`);
  expect(hint.classList.contains('is-halt')).toBe(false);
});

// A found Claude Code is a process seen running, never a registered resident,
// so its name takes nothing from a launch: the server's allocator never sees
// it. Quantities: the placeholder, and whether the typed name is refused.
test('a found row does not take its name from a launch in the folder of the same name', () => {
  const root = document.createElement('div');
  const rows = [
    { id: 'owner-1', name: 'owner', state: 'running' },
    { id: 'found/owner-1/4242-1', name: 'run-17', state: 'running', origin: 'found', parent_id: 'owner-1' },
  ] as unknown as ActivityRow[];
  renderBrowser(root, { ...here, path: '/home/op/run-17', resident_names: registeredNames(rows) } as never, h, NOW);
  const input = root.querySelector('[data-resident-name]') as HTMLInputElement;
  expect(input.placeholder).toBe('run-17');
  input.value = 'run-17';
  input.dispatchEvent(new Event('input', { bubbles: true }));
  const hint = root.querySelector('[data-resident-name-hint]') as HTMLElement;
  expect(hint.classList.contains('is-halt')).toBe(false);
  expect(hint.textContent).not.toContain('already used');
  // A registered row of that name still takes it.
  const held = [...rows, { id: 'r2', name: 'run-17', state: 'stopped' }] as unknown as ActivityRow[];
  renderBrowser(root, { ...here, path: '/home/op/run-17', resident_names: registeredNames(held) } as never, h, NOW);
  expect(input.placeholder).toBe('run-17 2');
});

test('the prediction follows the folder and the names the phone knows as they change', () => {
  const root = document.createElement('div');
  renderBrowser(root, { ...here, resident_names: [] } as never, h, NOW);
  renderBrowser(root, { ...here, resident_names: ['tunel'] } as never, h, NOW);
  expect((root.querySelector('[data-resident-name]') as HTMLInputElement).placeholder).toBe('tunel 2');
  renderBrowser(root, { ...here, path: '/home/op/Programs/pwa', resident_names: ['tunel'] } as never, h, NOW);
  expect((root.querySelector('[data-resident-name]') as HTMLInputElement).placeholder).toBe('pwa');
});

test('with the name field empty, a harness is enough to launch, and no name is sent', () => {
  const root = document.createElement('div');
  renderBrowser(root, { ...here, resident_names: ['tunel'] } as never, h, NOW);
  const launch = root.querySelector('[data-launch-here]') as HTMLButtonElement;
  expect(launch.disabled).toBe(true);
  chooseHarness(root, 'codex');
  expect(launch.disabled).toBe(false);
  launch.click();
  // The prediction is a hint, never the name: the server decides.
  expect(h.onLaunch).toHaveBeenCalledExactlyOnceWith(
    '/home/op/Programs/my_projects/tunel', false, 'codex', '', false,
  );
});

test('a typed name keeps its validation, with the short invalid-character sentence', () => {
  const root = document.createElement('div');
  renderBrowser(root, { ...here, resident_names: ['Build'] } as never, h, NOW);
  chooseHarness(root, 'claude-code');
  const hint = root.querySelector('[data-resident-name-hint]') as HTMLElement;
  const launch = root.querySelector('[data-launch-here]') as HTMLButtonElement;
  fillResidentName(root, 'Build');
  expect(hint.textContent).toContain('already used');
  expect(hint.classList.contains('is-halt')).toBe(true);
  expect(launch.disabled).toBe(true);
  fillResidentName(root, 'Build\uD800');
  expect(hint.textContent).toBe('That name has an invalid character.');
  expect(launch.disabled).toBe(true);
  fillResidentName(root, '   ');
  expect(hint.textContent).toBe('Leave empty to use “tunel”.');
  expect(launch.disabled).toBe(false);
});

test('launching beside another resident asks for no consent tick', () => {
  const root = document.createElement('div');
  renderBrowser(root, { ...here, here_sessions: 1, occupied_workspace: true,
    resident_names: ['tunel'] } as never, h, NOW);
  expect(root.querySelector('[data-occupied-warning]')?.textContent).toBe('This workspace already has a resident.');
  expect(root.querySelector('[data-launch-consent]')).toBeNull();
  expect(root.querySelector('[data-overwrite-acceptance]')).toBeNull();
  expect(root.textContent).not.toContain('will not prevent overwrites');
  chooseHarness(root, 'claude-code');
  const launch = root.querySelector('[data-launch-here]') as HTMLButtonElement;
  expect(launch.disabled).toBe(false);
  launch.click();
  expect(h.onLaunch).toHaveBeenCalledOnce();
});

test('the coordinator help is one short sentence', () => {
  const root = document.createElement('div');
  renderBrowser(root, here as never, h, NOW);
  expect(root.querySelector('[data-launch-help-content]')?.textContent)
    .toBe('A coordinator can message other residents.');
});

// The radio and the checkbox are drawn small, but each keeps a real, focusable
// 44px input over the drawing: transparent, never removed from the tab order,
// so a tap anywhere on the label and the keyboard both still reach it.
test('the harness radios and the coordinator checkbox are real inputs over a small drawn control', () => {
  const root = document.createElement('div');
  renderBrowser(root, here as never, h, NOW);
  for (const radio of root.querySelectorAll<HTMLInputElement>('[data-harness]')) {
    expect(radio.type).toBe('radio');
    expect(radio.parentElement?.classList.contains('launch-radio')).toBe(true);
    expect(radio.nextElementSibling?.tagName).toBe('I');
    expect(radio.tabIndex).toBeGreaterThanOrEqual(0);
  }
  const coordinator = root.querySelector('[data-coordinator]') as HTMLInputElement;
  expect(coordinator.type).toBe('checkbox');
  expect(coordinator.parentElement?.classList.contains('bulk-row-select')).toBe(true);
  expect(coordinator.nextElementSibling?.classList.contains('bulk-row-box')).toBe(true);
  expect(coordinator.tabIndex).toBeGreaterThanOrEqual(0);

  const rule = (selector: string) => {
    const at = APP_CSS.indexOf(`${selector}{`);
    expect(at, selector).toBeGreaterThanOrEqual(0);
    return APP_CSS.slice(at, APP_CSS.indexOf('}', at));
  };
  const input = rule('.launch-radio input');
  expect(input).toMatch(/opacity:0/);
  expect(input).toMatch(/width:44px/);
  expect(input).toMatch(/height:44px/);
  expect(input).not.toMatch(/display:none|visibility:hidden/);
  expect(rule('.launch-radio')).toMatch(/width:44px;height:44px/);
  expect(rule('.launch-radio i')).toMatch(/width:20px;height:20px/);
  expect(rule('.launch-radio input:checked + i')).toMatch(/border:6px solid var\(--accent\)/);
  // Keyboard focus lands on the transparent input, so the ring is drawn on
  // what the operator can see.
  expect(rule('.launch-radio input:focus-visible + i')).toMatch(/outline:2px solid var\(--accent\)/);
  expect(rule('.bulk-row-select input:focus-visible + .bulk-row-box')).toMatch(/outline:2px solid/);
});

test('a tap on a choice\'s drawing or its words toggles it, and so does the key press a focused input takes', () => {
  const root = document.createElement('div');
  document.body.appendChild(root);
  renderBrowser(root, here as never, h, NOW);
  const claude = root.querySelector('[data-harness="claude-code"]') as HTMLInputElement;
  const codex = root.querySelector('[data-harness="codex"]') as HTMLInputElement;
  (claude.nextElementSibling as HTMLElement).click();
  expect(claude.checked).toBe(true);
  Array.from(root.querySelectorAll<HTMLElement>('span')).find((span) => span.textContent === 'Codex')!.click();
  expect(codex.checked).toBe(true);
  expect(claude.checked).toBe(false);

  const coordinator = root.querySelector('[data-coordinator]') as HTMLInputElement;
  (coordinator.nextElementSibling as HTMLElement).click();
  expect(coordinator.checked).toBe(true);
  const words = Array.from(root.querySelectorAll<HTMLElement>('span'))
    .find((span) => span.textContent === 'Coordinator')!;
  words.click();
  expect(coordinator.checked).toBe(false);

  // jsdom runs no key handling of its own; Space on a focused checkbox or
  // radio is the browser activating the input, which is a click on it.
  coordinator.focus();
  expect(document.activeElement).toBe(coordinator);
  coordinator.click();
  expect(coordinator.checked).toBe(true);
  claude.focus();
  expect(document.activeElement).toBe(claude);
  claude.click();
  expect(claude.checked).toBe(true);
  (root.querySelector('[data-launch-here]') as HTMLButtonElement).click();
  expect(h.onLaunch).toHaveBeenCalledWith('/home/op/Programs/my_projects/tunel', false, 'claude-code', '', true);
  root.remove();
});

// Create & launch names its resident after the folder it creates, so with the
// name empty the prediction follows the new-folder field while it has text,
// and returns to the folder being shown when it is cleared.
test('the predicted name follows the new-folder field while it has text', () => {
  const root = document.createElement('div');
  renderBrowser(root, { ...here, resident_names: ['tunel', 'scratch'] } as never, h, NOW);
  const input = root.querySelector('[data-resident-name]') as HTMLInputElement;
  const hint = root.querySelector('[data-resident-name-hint]') as HTMLElement;
  const folder = root.querySelector('[data-new-dir]') as HTMLInputElement;
  const type = (value: string) => { folder.value = value; folder.dispatchEvent(new Event('input')); };
  expect(input.placeholder).toBe('tunel 2');
  expect(hint.textContent).toBe('Leave empty to use “tunel 2”.');
  type('fresh');
  expect(input.placeholder).toBe('fresh');
  expect(hint.textContent).toBe('Leave empty to use “fresh”.');
  type('scratch');
  expect(input.placeholder).toBe('scratch 2');
  expect(hint.textContent).toBe('Leave empty to use “scratch 2”.');
  type('  ');
  expect(input.placeholder).toBe('tunel 2');
  expect(hint.textContent).toBe('Leave empty to use “tunel 2”.');
});

test('a re-render keeps predicting from the folder name already typed', () => {
  const root = document.createElement('div');
  renderBrowser(root, { ...here, resident_names: [] } as never, h, NOW);
  const folder = root.querySelector('[data-new-dir]') as HTMLInputElement;
  folder.value = 'scratch';
  folder.dispatchEvent(new Event('input'));
  renderBrowser(root, { ...here, resident_names: ['scratch'] } as never, h, NOW);
  expect((root.querySelector('[data-resident-name]') as HTMLInputElement).placeholder).toBe('scratch 2');
});

/* ---------------------------------------------------------------------------
 * The model wheel under every harness row.
 *
 * The operator's words, verbatim:
 *   "when launching Ollama, the “Codex through Ollama” could be simplified to
 *    “Ollama”"
 *   "this model picker could be generalised to both Claude Code and Codex, so
 *    that users can choose from launch"
 * ------------------------------------------------------------------------- */

const ROW_PX = 44;
const asking = { ...h, onAskLaunchModels: vi.fn() };
const wheelHere = { path: '/p', parent: null, entries: [] };
type Row = { harness: 'claude-code' | 'codex'; provider?: 'ollama' };
const CLAUDE: Row = { harness: 'claude-code' };
const CODEX: Row = { harness: 'codex' };
const OLLAMA: Row = { harness: 'codex', provider: 'ollama' };
const dataHarness = (r: Row) => (r.provider ? `${r.harness}-${r.provider}` : r.harness);

function mountBrowser(): HTMLElement {
  const root = document.createElement('div');
  // In the document, as the app's root is: the wheel is centred by
  // `scrollTop`, which an engine applies only to a node it has laid out.
  document.body.append(root);
  renderBrowser(root, wheelHere as never, asking, NOW);
  return root;
}
function choose(root: HTMLElement, r: Row): void {
  const input = root.querySelector(`[data-harness="${dataHarness(r)}"]`) as HTMLInputElement;
  input.checked = true;
  input.dispatchEvent(new Event('change'));
}
const models = (row: Row, ids: string[], extra: { recent?: string[]; default?: string } = {}) => ({
  row, state: 'models' as const,
  models: ids.map((id) => ({ id, label: id, ...(row.provider ? { place: 'local' as const } : {}) })),
  recent: extra.recent ?? [],
  ...(extra.default !== undefined ? { default: extra.default } : {}),
});
const answer = (root: HTMLElement, launchModels: unknown) =>
  renderBrowser(root, { ...wheelHere, launchModels } as never, asking, NOW);
const scroller = (root: HTMLElement) => root.querySelector('[data-model-wheel]') as HTMLElement;
const launch = (root: HTMLElement) => (root.querySelector('[data-launch-here]') as HTMLButtonElement).click();
const lastLaunchOn = () => (h.onLaunch.mock.calls.at(-1) as unknown[]).slice(5);
beforeEach(() => { asking.onAskLaunchModels.mockClear(); document.body.replaceChildren(); });

test('the third harness row reads Ollama', () => {
  const root = mountBrowser();
  const labels = [...root.querySelectorAll('[data-harness]')].map((i) => i.closest('label')?.textContent);
  expect(labels).toEqual(['Claude Code', 'Codex', 'Ollama']);
});

test('choosing a harness row asks for that row’s models', () => {
  const root = mountBrowser();
  for (const r of [CLAUDE, CODEX, OLLAMA]) {
    choose(root, r);
    expect(asking.onAskLaunchModels).toHaveBeenLastCalledWith(r);
    expect(root.querySelector('[data-launch-models-slot]')?.textContent).toBe('Loading…');
  }
  expect(asking.onAskLaunchModels).toHaveBeenCalledTimes(3);
});

test('while the list is asked for, Claude Code and Codex launch with no model', () => {
  const root = mountBrowser();
  for (const r of [CLAUDE, CODEX]) {
    choose(root, r);
    answer(root, { row: r, state: 'asking' });
    expect((root.querySelector('[data-launch-here]') as HTMLButtonElement).disabled).toBe(false);
    launch(root);
    expect(h.onLaunch).toHaveBeenLastCalledWith('/p', false, r.harness, '', false);
  }
  // The Ollama row has no harness default to fall back on, so it waits.
  choose(root, OLLAMA);
  expect((root.querySelector('[data-launch-here]') as HTMLButtonElement).disabled).toBe(true);
});

test('launch carries the centred model, and the provider only for Ollama', () => {
  const root = mountBrowser();
  choose(root, CLAUDE);
  answer(root, models(CLAUDE, ['fable', 'haiku', 'opus', 'sonnet'], { default: 'opus' }));
  launch(root);
  expect(lastLaunchOn()).toEqual([{ harnessModel: 'opus' }]);
  choose(root, CODEX);
  answer(root, models(CODEX, ['gpt-a', 'gpt-b'], { default: 'gpt-b' }));
  launch(root);
  expect(lastLaunchOn()).toEqual([{ harnessModel: 'gpt-b' }]);
  choose(root, OLLAMA);
  answer(root, models(OLLAMA, ['gemma4:e4b', 'qwen3:0.6b'], { default: 'qwen3:0.6b' }));
  launch(root);
  expect(lastLaunchOn()).toEqual([{ provider: 'ollama', harnessModel: 'qwen3:0.6b' }]);
  expect(h.onLaunch).toHaveBeenLastCalledWith('/p', false, 'codex', '', false,
    { provider: 'ollama', harnessModel: 'qwen3:0.6b' });
});

test('launch straight after tapping a row sends the row the band shows at that instant', () => {
  const root = mountBrowser();
  choose(root, CODEX);
  answer(root, models(CODEX, ['a', 'b', 'c', 'd', 'e'], { default: 'a' }));
  // A real engine's smooth scroll has only just started when the tap lands:
  // the scroller has not moved yet, so the band still shows `a`.
  scroller(root).scrollTo = (() => {}) as never;
  (root.querySelector('[data-wheel-row="d"]') as HTMLElement).click();
  launch(root);
  expect(lastLaunchOn()).toEqual([{ harnessModel: 'a' }]);
  // One frame later the scroll has passed `b`.
  scroller(root).scrollTop = 1.2 * ROW_PX;
  launch(root);
  expect(lastLaunchOn()).toEqual([{ harnessModel: 'b' }]);
});

test('launch mid-scroll sends the row nearest the band', () => {
  const root = mountBrowser();
  choose(root, OLLAMA);
  answer(root, models(OLLAMA, ['a', 'b', 'c', 'd', 'e'], { default: 'a' }));
  scroller(root).scrollTop = 2.6 * ROW_PX;
  launch(root);
  expect(lastLaunchOn()).toEqual([{ provider: 'ollama', harnessModel: 'd' }]);
});

test('a render with the same answer keeps the wheel node and its scroll position', () => {
  const root = mountBrowser();
  choose(root, CODEX);
  const list = models(CODEX, ['a', 'b', 'c', 'd'], { default: 'a' });
  answer(root, list);
  const node = scroller(root);
  const row = root.querySelector('[data-wheel-row="c"]');
  node.scrollTop = 2 * ROW_PX;
  // A heartbeat, another resident starting: the same answer again.
  answer(root, list);
  answer(root, { ...list, models: [...list.models] });
  expect(scroller(root)).toBe(node);
  expect(root.querySelector('[data-wheel-row="c"]')).toBe(row);
  expect(scroller(root).scrollTop).toBe(2 * ROW_PX);
  launch(root);
  expect(lastLaunchOn()).toEqual([{ harnessModel: 'c' }]);
});

test('an answer for another harness row is not drawn', () => {
  const root = mountBrowser();
  choose(root, CLAUDE);
  answer(root, models(CODEX, ['gpt-a', 'gpt-b']));
  expect(root.querySelector('[data-model-wheel]')).toBeNull();
  expect(root.querySelector('[data-launch-models-slot]')?.textContent).toBe('Loading…');
  launch(root);
  expect(h.onLaunch).toHaveBeenLastCalledWith('/p', false, 'claude-code', '', false);
});

test('a refused ask ends the wait with the reason’s existing words', () => {
  const root = mountBrowser();
  choose(root, CODEX);
  const sentence = 'it was signed too long ago — send it again';
  answer(root, { row: CODEX, state: 'refused', sentence });
  const line = root.querySelector('[data-launch-models-refused]');
  expect(line?.textContent).toBe(sentence);
  expect(line?.className).toBe('hint');
  expect(root.querySelector('[data-launch-models-slot]')?.textContent).toBe(sentence);
  // Claude Code and Codex still launch, on the harness's own default.
  launch(root);
  expect(h.onLaunch).toHaveBeenLastCalledWith('/p', false, 'codex', '', false);
});

test('the Ollama row keeps its two sentences and hides the launch', () => {
  for (const [launchModels, sentence] of [
    [{ row: OLLAMA, state: 'unreachable' }, 'Ollama is not answering on this computer.'],
    [models(OLLAMA, []), 'Ollama has no models yet. Pull one on this computer first.'],
  ] as const) {
    const root = mountBrowser();
    choose(root, OLLAMA);
    answer(root, launchModels);
    expect(root.querySelector('[data-launch-models-slot]')?.textContent).toBe(sentence);
    expect((root.querySelector('[data-launch-here]') as HTMLButtonElement).hidden).toBe(true);
    expect((root.querySelector('[data-create-launch]') as HTMLButtonElement).hidden).toBe(true);
  }
});

test('a Codex list that came back empty draws no wheel and still launches without a model', () => {
  for (const launchModels of [models(CODEX, []), { row: CODEX, state: 'unreachable' }]) {
    const root = mountBrowser();
    choose(root, CODEX);
    answer(root, launchModels);
    expect(root.querySelector('[data-model-wheel]')).toBeNull();
    expect(root.querySelector('[data-launch-models-slot]')?.textContent).toBe('');
    const here = root.querySelector('[data-launch-here]') as HTMLButtonElement;
    expect(here.hidden).toBe(false);
    launch(root);
    expect(h.onLaunch).toHaveBeenLastCalledWith('/p', false, 'codex', '', false);
  }
});

test('the wheel opens on the newest recent model, else the harness default', () => {
  let root = mountBrowser();
  choose(root, CODEX);
  answer(root, models(CODEX, ['a', 'b', 'c', 'd'], { recent: ['c', 'a'], default: 'd' }));
  expect(root.querySelector('[data-centred]')?.getAttribute('data-wheel-row')).toBe('c');
  // Recent first, newest first, then the rest by name.
  expect([...root.querySelectorAll('[data-wheel-row]')].map((r) => r.getAttribute('data-wheel-row')))
    .toEqual(['c', 'a', 'b', 'd']);
  root = mountBrowser();
  choose(root, CLAUDE);
  answer(root, models(CLAUDE, ['fable', 'haiku', 'opus', 'sonnet'], { default: 'opus' }));
  expect(root.querySelector('[data-centred]')?.getAttribute('data-wheel-row')).toBe('opus');
  launch(root);
  expect(lastLaunchOn()).toEqual([{ harnessModel: 'opus' }]);
});
