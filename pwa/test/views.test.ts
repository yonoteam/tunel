// @vitest-environment jsdom
import { readFileSync } from 'node:fs';
import { test, expect, vi } from 'vitest';
import { renderLanding } from './helpers/landing.js';
import { renderBrowser } from '../src/views/browse.js';
import { type SessionState } from '../src/views/session.js';
import { renderSessionFixture as renderSession } from './helpers/session-fixture.js';
import { renderWorkspaces } from '../src/views/workspaces.js';
import { harnessBadgeText } from '../src/views/list.js';
import { groupWorkspaces } from '../src/model/workspaces.js';

const noop = {
  onOpenModel: vi.fn(), onBack: vi.fn(), onSend: vi.fn(), onStop: vi.fn(),
  onSetNotify: vi.fn(),
  onOpenBrowser: vi.fn(), onBrowse: vi.fn(), onLaunch: vi.fn(), onCloseBrowser: vi.fn(), onResume: vi.fn(),
  onToggleEdit: vi.fn(), onConfirmForget: vi.fn(), onForget: vi.fn(), onApproval: vi.fn(),
  onDraftChanged: vi.fn(),
};

test('the low-disk warning reads Low disk space. Avoid large writes., with a ▸ and a ×, and no inline style', () => {
  const root = document.createElement('div');
  const warnings = [{ kind: 'disk' as const, path: '/work', available_bytes: 15 * 1024 ** 3, total_bytes: 100 * 1024 ** 3, level: 'warning' as const }];
  renderWorkspaces(root, [], noop, { warnings });
  renderWorkspaces(root, [], noop, { warnings });
  expect(root.querySelectorAll('[data-disk-warning]')).toHaveLength(1);
  const banner = root.querySelector('[data-disk-warning]') as HTMLElement;
  expect(banner.className).toBe('statusbanner is-pending');
  expect(banner.getAttribute('style')).toBeNull();
  const disclosure = banner.querySelector('.s-main details.unfold') as HTMLDetailsElement;
  expect(disclosure.open).toBe(false);
  expect(disclosure.querySelector('summary')?.textContent).toBe('Low disk space. Avoid large writes.');
  expect(disclosure.querySelector('[data-unfold-text]')?.textContent).toBe(
    'A filesystem the residents write to is low on space. Free space there before large writes.\n\n'
    + 'path: /work\nfree: 15.0 GiB of 100.0 GiB (15.0%)\nlevel: warning');
  expect(banner.lastElementChild?.hasAttribute('data-dismiss')).toBe(true);
  expect(banner.querySelectorAll('button')).toHaveLength(1);
  expect((root.querySelector('[data-new-resident]') as HTMLButtonElement).disabled).toBe(false);
  renderWorkspaces(root, [], noop, { warnings: [] });
  expect(root.querySelector('[data-disk-warning]')).toBeNull();
});

// Session shell reuse, stop outcomes and trace rendering are tested in
// `views/session.test.ts`. Keep the folder button here with explorer entry
// and browse interactions.

/** Omit `onOpenFiles` from `noop` to exercise the no-handler case separately
 *  from the app's wired explorer entry. */
const explorer = { ...noop, onOpenFiles: vi.fn() };

const session = (over: Partial<SessionState> = {}): SessionState => ({
  mode: 'running', stateWord: 'running', frames: [], stop: null,
  resume: null, chat: null, ...over,
});

test('an open session offers a way into the files it is working on', () => {
  explorer.onOpenFiles.mockClear();
  const root = document.createElement('div');
  renderSession(root, 'm1', session(), explorer);

  const btn = root.querySelector('[data-open-files]') as HTMLButtonElement;
  expect(btn).toBeTruthy();
  // A native button participates in the target gate. An unmarked div
  // control would escape the 44px check.
  expect(btn.tagName).toBe('BUTTON');
  // Check top-bar structure here. jsdom has no geometry, so the device layer
  // measures the button's actual screen position.
  const top = root.querySelector('[data-session-top]') as HTMLElement;
  const actions = top.querySelector('[data-session-trailing-actions]') as HTMLElement;
  expect(top.lastElementChild).toBe(actions);
  expect(actions.lastElementChild).toBe(btn);

  // This unit test checks the requested session id, not explorer opening.
  // A button retaining the previous session's handler must fail the call check.
  expect(btn.getAttribute('data-open-files')).toBe('m1');
  btn.click();
  expect(explorer.onOpenFiles).toHaveBeenCalledWith('m1');
});

test('the folder button asks for the session on screen, not the one before it', () => {
  explorer.onOpenFiles.mockClear();
  const root = document.createElement('div');
  renderSession(root, 'alpha', session(), explorer);
  renderSession(root, 'beta', session(), explorer);

  // Rebuilding for another model must not retain a second folder button
  // whose target belongs to the previous session.
  expect(root.querySelectorAll('[data-open-files]').length).toBe(1);
  const btn = root.querySelector('[data-open-files]') as HTMLButtonElement;
  expect(btn.getAttribute('data-open-files')).toBe('beta');
  btn.click();
  expect(explorer.onOpenFiles).toHaveBeenCalledTimes(1);
  expect(explorer.onOpenFiles).toHaveBeenCalledWith('beta');
});

test('no folder button where there is nothing to open one with', () => {
  const root = document.createElement('div');
  // Without `onOpenFiles`, a rendered button would be tappable but inert.
  renderSession(root, 'm1', session(), noop);
  expect(root.querySelector('[data-open-files]')).toBeNull();
});

test('a launch notice on the model list is visible with a status role', () => {
  const root = document.createElement('div');
  renderLanding(root, [], 'live', noop, 'm3 started');
  const notice = root.querySelector('[data-launch-notice]') as HTMLElement;
  expect(notice).toBeTruthy();
  expect(notice.getAttribute('role')).toBe('status');
  expect(notice.textContent).toContain('m3 started');
});

test('the model list renders no notice slot when there is nothing to say', () => {
  const root = document.createElement('div');
  renderLanding(root, [], 'live', noop);
  expect(root.querySelector('[data-launch-notice]')).toBeNull();
});

test('the landing offers a new-resident control', () => {
  const root = document.createElement('div');
  renderLanding(root, [], 'live', noop);
  const btn = root.querySelector('[data-new-resident]') as HTMLElement;
  expect(btn).toBeTruthy();
  btn.click();
  expect(noop.onOpenBrowser).toHaveBeenCalled();
});

test('the browser lists directories and descends on a tap', () => {
  const root = document.createElement('div');
  renderBrowser(root, {
    path: '/p', parent: null,
    entries: [{ name: 'alpha', sessions: 0, modified: 0 }, { name: 'beta', sessions: 1, modified: 0 }],
  }, noop);
  expect(root.querySelector('[data-crumb][aria-current="page"]')?.textContent).toBe('p');
  // Target the inner rowhit button: a data-dir row is a div so row actions
  // do not nest buttons.
  const alpha = root.querySelector('[data-dir="alpha"] .rowhit') as HTMLElement;
  alpha.click();
  expect(noop.onBrowse).toHaveBeenCalledWith('/p/alpha');
});

test('a directory a resident already owns is marked', () => {
  const root = document.createElement('div');
  renderBrowser(root, { path: '/p', parent: null, entries: [{ name: 'beta', sessions: 1, modified: 0 }] }, noop);
  const beta = root.querySelector('[data-dir="beta"]') as HTMLElement;
  expect(beta.hasAttribute('data-occupied')).toBe(true);
});

// Breadcrumb navigation and clicks are tested in `views/browse.test.ts`.

test('launch here asks to launch the current path without creating it', () => {
  const root = document.createElement('div');
  renderBrowser(root, { path: '/p/a', parent: '/p', entries: [] }, noop);
  const residentName = root.querySelector('[data-resident-name]') as HTMLInputElement;
  residentName.value = 'Tester';
  residentName.dispatchEvent(new Event('input'));
  const harness = root.querySelector('[data-harness="claude-code"]') as HTMLInputElement;
  harness.checked = true;
  harness.dispatchEvent(new Event('change'));
  (root.querySelector('[data-launch-here]') as HTMLElement).click();
  expect(noop.onLaunch).toHaveBeenCalledWith('/p/a', false, 'claude-code', 'Tester', false);
});

test('a new directory is launched with create set', () => {
  const root = document.createElement('div');
  renderBrowser(root, { path: '/p', parent: null, entries: [] }, noop);
  const residentName = root.querySelector('[data-resident-name]') as HTMLInputElement;
  residentName.value = 'Tester';
  residentName.dispatchEvent(new Event('input'));
  const input = root.querySelector('[data-new-dir]') as HTMLInputElement;
  input.value = 'foobar';
  input.dispatchEvent(new Event('input'));
  const harness = root.querySelector('[data-harness="claude-code"]') as HTMLInputElement;
  harness.checked = true;
  harness.dispatchEvent(new Event('change'));
  (root.querySelector('[data-create-launch]') as HTMLElement).click();
  expect(noop.onLaunch).toHaveBeenCalledWith('/p/foobar', true, 'claude-code', 'Tester', false);
});

test('a name with a path separator is refused rather than nested', () => {
  const root = document.createElement('div');
  renderBrowser(root, { path: '/p', parent: null, entries: [] }, noop);
  (noop.onLaunch as ReturnType<typeof vi.fn>).mockClear();
  const input = root.querySelector('[data-new-dir]') as HTMLInputElement;
  input.value = 'foo/bar';
  input.dispatchEvent(new Event('input'));
  (root.querySelector('[data-create-launch]') as HTMLElement).click();
  expect(noop.onLaunch).not.toHaveBeenCalled();
});

test('an empty new-directory name launches nothing', () => {
  const root = document.createElement('div');
  renderBrowser(root, { path: '/p', parent: null, entries: [] }, noop);
  (noop.onLaunch as ReturnType<typeof vi.fn>).mockClear();
  (root.querySelector('[data-create-launch]') as HTMLElement).click();
  expect(noop.onLaunch).not.toHaveBeenCalled();
});

test('a refusal is shown verbatim and the browser stays where it was', () => {
  const root = document.createElement('div');
  renderBrowser(root, {
    path: '/p', parent: null, entries: [],
    notice: '/p/x is already running m3',
  }, noop);
  expect((root.querySelector('[data-browse-notice]') as HTMLElement).textContent)
    .toContain('already running m3');
  expect(root.querySelector('[data-crumb][aria-current="page"]')?.textContent).toBe('p');
});

test('before the first listing arrives, the browser offers no launch control', () => {
  // An empty path is the pre-listing placeholder. Showing launch controls
  // would invite an empty-path request, then reject it as missing a directory
  // even though the operator selected Launch here.
  const root = document.createElement('div');
  renderBrowser(root, { path: '', parent: null, entries: [] }, noop);
  expect(root.querySelector('[data-launch-here]')).toBeNull();
  expect(root.querySelector('[data-create-launch]')).toBeNull();
  expect(root.querySelector('[data-new-dir]')).toBeNull();
});

test('a listing error is shown', () => {
  const root = document.createElement('div');
  renderBrowser(root, { path: '/x', parent: null, entries: [], error: 'outside the root' }, noop);
  expect((root.querySelector('[data-browse-error]') as HTMLElement).textContent)
    .toContain('outside the root');
});

test('a re-render keeps the new-directory input and what was half-typed into it', () => {
  const root = document.createElement('div');
  renderBrowser(root, { path: '/p', parent: null, entries: [{ name: 'a', sessions: 0, modified: 0 }] }, noop);
  const input = root.querySelector('[data-new-dir]') as HTMLInputElement;
  input.value = 'half-typed';

  // Activity updates can redraw the app during typing. Replacing a focused
  // input dismisses the iOS keyboard mid-word, so preserve the input node.
  renderBrowser(root, {
    path: '/p', parent: null,
    entries: [{ name: 'a', sessions: 0, modified: 0 }, { name: 'b', sessions: 0, modified: 0 }],
  }, noop);

  const after = root.querySelector('[data-new-dir]') as HTMLInputElement;
  expect(after).toBe(input);
  expect(after.value).toBe('half-typed');
  expect(root.querySelectorAll('[data-dir]').length).toBe(2);
});

test('after navigating, launch here uses the directory now shown', () => {
  const root = document.createElement('div');
  renderBrowser(root, { path: '/p', parent: null, entries: [] }, noop);
  // Shell reuse must update the launch handler's path after navigation.
  renderBrowser(root, { path: '/p/a', parent: '/p', entries: [] }, noop);
  const residentName = root.querySelector('[data-resident-name]') as HTMLInputElement;
  residentName.value = 'Tester';
  residentName.dispatchEvent(new Event('input'));
  const harness = root.querySelector('[data-harness="claude-code"]') as HTMLInputElement;
  harness.checked = true;
  harness.dispatchEvent(new Event('change'));
  (noop.onLaunch as ReturnType<typeof vi.fn>).mockClear();
  (root.querySelector('[data-launch-here]') as HTMLElement).click();
  expect(noop.onLaunch).toHaveBeenCalledWith('/p/a', false, 'claude-code', 'Tester', false);
});

test('the session list no longer carries the build id or the deploy key', () => {
  // Keep build and deploy-key controls in Settings so routine session-list
  // use does not require navigating past permanently visible setup details.
  const root = document.createElement('div');
  renderLanding(root, [], 'live', noop, undefined, 'tunel-shell-d6edf88c7f04');
  expect(root.querySelector('[data-build-id]')).toBeNull();
  expect(root.querySelector('[data-deploy-enroll]')).toBeNull();
  expect(root.querySelector('[data-masthead]')).toBeNull();
});

test('the gear is drawn even on an empty server, unlike Edit', () => {
  // Empty Edit has no actions, but Settings remains useful for checking
  // build identity when the list is unexpectedly empty.
  const root = document.createElement('div');
  renderLanding(root, [], 'live', { ...noop, onOpenSettings: () => {} } as never);
  expect(root.querySelector('[data-open-settings]')).toBeTruthy();
  expect(root.querySelector('[data-edit-residents]')).toBeNull();
});

test('the gear names itself for anyone listening rather than looking', () => {
  const root = document.createElement('div');
  renderLanding(root, [], 'live', { ...noop, onOpenSettings: () => {} } as never);
  const gear = root.querySelector('[data-open-settings]') as HTMLElement;
  expect(gear.tagName).toBe('BUTTON');
  expect(gear.getAttribute('aria-label')).toBe('Settings');
});

test('a build with no settings handler draws no gear, rather than a dead one', () => {
  const root = document.createElement('div');
  renderLanding(root, [], 'live', noop);
  expect(root.querySelector('[data-build-id]')).toBeNull();
});

test('a refusal notice is allowed to wrap', () => {
  const root = document.createElement('div');
  renderBrowser(root, {
    path: '/home/op/Programs/my_projects/tunel/tmp',
    parent: null,
    entries: [],
    notice: 'That folder could not be opened.',
  }, noop);
  const notice = root.querySelector('[data-browse-notice]') as HTMLElement;
  expect(notice).toBeTruthy();
  // jsdom cannot prove wrapping. Check the class that selects the
  // overflow rule. The real browser measures rendered overflow.
  expect(notice.className).toContain('browse-notice');
});

test('the refusal notice may break a long path', () => {
  const css = readFileSync('./public/app.css', 'utf8');
  const rule = css.slice(css.indexOf('.browse-notice{'), css.indexOf('.browse-loading{'));
  expect(rule).toContain('overflow-wrap:anywhere');
});

// iOS text autosizing enlarges landscape text and recomputes it only on
// relayout. Returning to portrait can therefore leave unchanged screens
// enlarged until navigation. Opt out at the root. Linux WebKit does not
// reproduce autosizing, so this test checks the rule rather than its effect.
test('the root opts out of the engine enlarging text in landscape', () => {
  const css = readFileSync('./public/app.css', 'utf8');
  const html = /(?:^|\n)html\{([^}]*)\}/.exec(css)?.[1] ?? '';
  expect(html).toContain('-webkit-text-size-adjust:100%');
  expect(html).toMatch(/(?:^|;)text-size-adjust:100%/);
});



import { renderSettings, lastConnected, enrolledLine, renameProblem } from '../src/views/settings.js';
import {
  parseDeviceList, devicesListed, initialDevices, revokeAsked, revokeAcked, revokeUnanswered, revokeRefusal, revokeRefusalSentence,
  renameAsked, renameRefused, RENAME_SENTENCE,
} from '../src/model/devices.js';
import { SLIDE_THRESHOLD } from '../src/views/slider.js';

/** Supply `this_one` and `revocable` exactly as server decisions in
 *  `device_list`. The app must not derive those authority fields. */
const deviceListBody = {
  devices: [
    {
      device_id: 'a', name: 'iPhone', fingerprint: 'aaaabbbbccccdddd',
      enrolled_at: Date.UTC(2026, 7, 1), this_one: true, revocable: false, note: null,
    },
    {
      device_id: 'b', name: 'Spare', fingerprint: '1111222233334444',
      enrolled_at: Date.UTC(2026, 7, 20), this_one: false, revocable: true, note: null,
      last_seen_at: new Date(2026, 10, 9, 8, 0).getTime(),
    },
    {
      device_id: 'c', name: 'August phone', fingerprint: '9999888877776666',
      enrolled_at: Date.UTC(2026, 6, 3), this_one: false, revocable: false,
      note: 'remove at the desk: tunneld revoke 9999888877776666',
    },
  ],
};

/** Omit `onRevoke` from `noop` to test absence of a control when no handler
 *  can send the request. A slider that moves but sends nothing is misleading. */
const revoker = { ...noop, onRevoke: vi.fn() };

function devicesState(over: { pending?: string; nonce?: string } = {}) {
  const parsed = parseDeviceList(deviceListBody);
  if (!parsed.ok) throw new Error(parsed.reason);
  let s = devicesListed(initialDevices, parsed.value).state;
  if (over.pending) s = revokeAsked(s, over.pending, over.nonce ?? 'n1').state;
  return s;
}

const settingsView = (over: Record<string, unknown> = {}) => ({
  buildId: 'tunel-shell-abc', server: '10.7.0.1:8443', now: new Date(2026, 10, 9, 12, 0).getTime(),
  deployEnroll: { hasKey: false, busy: false, progress: null, error: null, fingerprint: null },
  devices: devicesState(),
  display: { formatMessages: true, thinkingAnimation: true },
  ...over,
});

test('Settings Back names the workspace landing destination', () => {
  const root = document.createElement('div');
  renderSettings(root, settingsView(), revoker);
  expect(root.querySelector('[data-settings-back]')?.textContent).toBe('Workspaces');
});

test('what the deploy key is for is behind the ? at the right of its heading', () => {
  const root = document.createElement('div');
  renderSettings(root, settingsView(), revoker);
  const group = root.querySelector('[data-settings-group="deploy-key"]') as HTMLElement;
  const q = group.querySelector('button[data-help="Deploy key"]') as HTMLButtonElement;
  const text = group.querySelector('[data-help-text="Deploy key"]') as HTMLElement;
  expect(q.parentElement!.querySelector('.eyebrow')).not.toBeNull();
  expect(q.parentElement!.lastElementChild).toBe(q);
  expect(group.querySelectorAll('[data-help]').length).toBe(1);
  expect(text.hidden).toBe(true);
  q.click();
  expect(text.hidden).toBe(false);
  expect(root.textContent).not.toContain('lets this phone');
});

test('the devices group lists every device and marks the one in your hand', () => {
  const root = document.createElement('div');
  renderSettings(root, settingsView(), revoker);

  const rows = Array.from(root.querySelectorAll('[data-device]')) as HTMLElement[];
  expect(rows.map((r) => r.getAttribute('data-device'))).toEqual(['a', 'b', 'c']);
  expect(rows[0]!.querySelector('.name')?.textContent).toBe('iPhone');
  expect(rows[0]!.querySelector('[data-enrolled]')?.textContent).toBe('Enrolled 1 August 2026 · aaaabbbbccccdddd');
  // Only this device offers Rename, using the landing Edit button's class.
  expect(rows[0]!.querySelector('[data-this-one]')?.textContent).toBe('This device');
  const rename = rows[0]!.querySelector('[data-rename]') as HTMLButtonElement;
  expect(rename.textContent).toBe('Rename');
  expect(rename.className).toBe('btn--text');
  expect(root.querySelectorAll('[data-rename]').length).toBe(1);
  expect((rows[0]!.querySelector('[data-last-connected]') as HTMLElement).hidden).toBe(true);
  expect(rows[1]!.querySelector('[data-last-connected]')?.textContent).toBe('Last connected today');
  expect(rows[2]!.querySelector('[data-last-connected]')?.textContent).toBe('Last connection unknown');

  // Omit self-revocation entirely rather than show a disabled slider.
  expect(rows[0]!.querySelector('[data-this-one]')).not.toBeNull();
  expect(rows[0]!.querySelector('[data-revoke]')).toBeNull();

  // Respect server-provided `revocable` rather than inferring eligibility.
  const sliders = Array.from(root.querySelectorAll('[data-revoke]')) as HTMLElement[];
  expect(sliders.map((s) => s.getAttribute('data-revoke'))).toEqual(['b']);
  expect(sliders[0]!.querySelector('.slider-label')?.textContent).toBe('Slide to remove this device');
  expect(sliders[0]!.textContent).not.toContain('tunnel peer');
  // The knob is the touch target. Its `data-tap` opts it into target
  // measurement independently of the full-width slider track.
  expect(sliders[0]!.querySelector('[data-slider-knob][data-tap]')).not.toBeNull();
});

// Deliberate choice: the device screen omits desk-command notes.
// Mutation: draw `row.note` in the 'none' tail; the text assertion fails.
test('a device with no tunnel address shows no desk note and no slider', () => {
  const root = document.createElement('div');
  renderSettings(root, settingsView(), revoker);

  const row = root.querySelector('[data-device="c"]') as HTMLElement;
  expect(row.textContent).not.toContain('tunneld revoke');
  expect((row.querySelector('[data-device-tail]') as HTMLElement).children.length).toBe(0);
  expect(row.querySelector('[data-revoke]')).toBeNull();
  expect(row.querySelector('[data-this-one]')).toBeNull();
});

test('a slide on a device asks for that device and no other', () => {
  // Presence assertions cannot detect an unwired handler. Check the target
  // id and actual call when activating the control.
  const root = document.createElement('div');
  const onRevoke = vi.fn();
  renderSettings(root, settingsView(), { ...noop, onRevoke });

  const track = root.querySelector('[data-revoke="b"]') as HTMLElement;
  track.dispatchEvent(new window.KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
  expect(onRevoke).toHaveBeenCalledWith('b');
  expect(onRevoke).toHaveBeenCalledTimes(1);
});

test('re-rendering with the same devices patches the rows rather than rebuilding them', () => {
  // Activity-map redraws can occur mid-slide. Preserve row and slider nodes
  // so an active gesture continues.
  const root = document.createElement('div');
  const v = settingsView();
  renderSettings(root, v, revoker);
  const before = root.querySelector('[data-device="b"]');
  const beforeSlider = root.querySelector('[data-revoke="b"]');
  // Null identity on both renders would pass even if the slot never existed.
  expect(before).not.toBeNull();
  expect(beforeSlider).not.toBeNull();

  renderSettings(root, { ...v }, revoker);
  expect(root.querySelector('[data-device="b"]')).toBe(before);
  // Row identity alone cannot detect a rebuilt slider cancelling a drag.
  expect(root.querySelector('[data-revoke="b"]')).toBe(beforeSlider);
});

test("a pending revoke disables that row's slider and no other", () => {
  const root = document.createElement('div');
  renderSettings(root, settingsView({ devices: devicesState({ pending: 'b' }) }), revoker);

  const pending = root.querySelector('[data-revoke="b"]') as HTMLElement;
  expect(pending.getAttribute('aria-disabled')).toBe('true');
  expect(root.querySelector('[data-device="b"]')?.getAttribute('data-revoking')).toBe('true');
});

test('a slide on a row already waiting on its answer asks nothing again', () => {
  const root = document.createElement('div');
  const onRevoke = vi.fn();
  renderSettings(root, settingsView({ devices: devicesState({ pending: 'b' }) }), { ...noop, onRevoke });

  const track = root.querySelector('[data-revoke="b"]') as HTMLElement;
  track.dispatchEvent(new window.KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
  expect(onRevoke).not.toHaveBeenCalled();
  expect(SLIDE_THRESHOLD).toBeGreaterThan(0);
});

test('a device the server has stopped listing leaves the screen', () => {
  const root = document.createElement('div');
  renderSettings(root, settingsView(), noop);
  expect(root.querySelector('[data-device="b"]')).not.toBeNull();

  const parsed = parseDeviceList({ devices: deviceListBody.devices.filter((d) => d.device_id !== 'b') });
  if (!parsed.ok) throw new Error(parsed.reason);
  renderSettings(root, settingsView({ devices: devicesListed(initialDevices, parsed.value).state }), noop);
  expect(root.querySelector('[data-device="b"]')).toBeNull();
  expect(root.querySelectorAll('[data-device]').length).toBe(2);
});

test('a refused revoke is a sentence on the screen, not a silence', () => {
  const root = document.createElement('div');
  const asked = devicesState({ pending: 'b', nonce: 'rv1' });
  const devices = revokeAcked(asked, { nonce: 'rv1', ok: false, reason: 'helper-unavailable' }).state;
  renderSettings(root, settingsView({ devices }), noop);
  const err = root.querySelector('[data-devices-error]') as HTMLElement;
  expect(err.textContent).toBe('Removing isn’t available here. Nothing changed.');
});

// Mutation: put back a line under the Devices heading; the first child
// after the heading is no longer the error slot.
test('Devices and About draw no line that repeats their heading', () => {
  const root = document.createElement('div');
  renderSettings(root, settingsView(), noop);
  const devices = root.querySelector('[data-settings-devices]') as HTMLElement;
  expect(devices.children[1]!.hasAttribute('data-devices-error-slot')).toBe(true);
  const app = root.querySelector('[data-settings-app]') as HTMLElement;
  const info = app.querySelector('[data-settings-app-info]')!;
  expect(Array.from(info.children).map((row) => row.querySelector('.kv-key')?.textContent)).toEqual(['Build', 'Server']);
  expect(app.textContent?.match(/About/g)).toEqual(['About']);
  expect(root.textContent).not.toMatch(/tunnel peer|enrolled on this server|does not seem to have landed/);
});

test('the last connection is today, yesterday, a day and month, or unknown', () => {
  const now = new Date(2026, 10, 9, 0, 30).getTime();
  expect(lastConnected(new Date(2026, 10, 9, 0, 1).getTime(), now)).toBe('Last connected today');
  expect(lastConnected(new Date(2026, 10, 8, 23, 59).getTime(), now)).toBe('Last connected yesterday');
  expect(lastConnected(new Date(2026, 10, 8, 0, 0).getTime(), now)).toBe('Last connected yesterday');
  expect(lastConnected(new Date(2026, 10, 7, 23, 59).getTime(), now)).toBe('Last connected 7 November');
  expect(lastConnected(new Date(2026, 7, 23, 12).getTime(), now)).toBe('Last connected 23 August');
  expect(lastConnected(new Date(2026, 9, 31, 20).getTime(), new Date(2026, 10, 1, 9).getTime()))
    .toBe('Last connected yesterday');
  // Clock skew ahead of the phone should display today, not a future date.
  expect(lastConnected(now + 3_600_000, now)).toBe('Last connected today');
  expect(lastConnected(0, now)).toBe('Last connection unknown');
});

test('the enrolment line is the UTC day, spelled out, and the fingerprint', () => {
  expect(enrolledLine({ enrolled_at: Date.UTC(2026, 7, 16, 23, 30), fingerprint: '3f3dc58b5cfe4e06' }))
    .toBe('Enrolled 16 August 2026 · 3f3dc58b5cfe4e06');
});

test('a name is refused blank or past 32 characters, counted by code point', () => {
  expect(renameProblem('')).toBe(RENAME_SENTENCE.blank);
  expect(renameProblem('x'.repeat(32))).toBeNull();
  expect(renameProblem('x'.repeat(33))).toBe(RENAME_SENTENCE.too_long);
  // Count Unicode code points like the server: 32 emoji occupy 64 UTF-16 units.
  expect(renameProblem('\u{1F600}'.repeat(32))).toBeNull();
});

/** A ring shown only sometimes is hidden by its slot, never by itself. */
function shown(q: Element): boolean {
  return q.closest('[hidden]') === null;
}

function openRename(root: HTMLElement): HTMLInputElement {
  (root.querySelector('[data-rename]') as HTMLButtonElement).click();
  return root.querySelector('[data-rename-input]') as HTMLInputElement;
}

// Mutation: send `input.value` untrimmed; the call
// assertion fails.
test('Rename opens the name field and Save sends the trimmed name', () => {
  const root = document.createElement('div');
  const onRenameDevice = vi.fn();
  renderSettings(root, settingsView(), { ...revoker, onRenameDevice });
  const input = openRename(root);
  expect((root.querySelector('[data-rename-editor]') as HTMLElement).hidden).toBe(false);
  expect(root.querySelector('[data-rename]')!.textContent).toBe('Cancel');
  expect(input.value).toBe('iPhone');
  expect(root.querySelector('[data-rename-save]')!.textContent).toBe('Save');
  input.value = '  Work iPad  ';
  (root.querySelector('[data-rename-save]') as HTMLButtonElement).click();
  expect(onRenameDevice).toHaveBeenCalledWith('Work iPad');
  expect((root.querySelector('[data-rename-editor]') as HTMLElement).hidden).toBe(true);
  expect(root.querySelector('[data-rename]')!.textContent).toBe('Rename');
});

// Mutation: close the editor before
// asking the handler, as it did; the editor reads hidden.
test('a rename with no link to carry it keeps the field open with the typed name', () => {
  const root = document.createElement('div');
  const onRenameDevice = vi.fn(() => false);
  renderSettings(root, settingsView(), { ...revoker, onRenameDevice });
  const input = openRename(root);
  input.value = 'Work iPad';
  (root.querySelector('[data-rename-save]') as HTMLButtonElement).click();
  expect(onRenameDevice).toHaveBeenCalledWith('Work iPad');
  expect((root.querySelector('[data-rename-editor]') as HTMLElement).hidden).toBe(false);
  expect(input.value).toBe('Work iPad');
  expect(root.querySelector('[data-rename]')!.textContent).toBe('Cancel');
  expect(root.querySelector('[data-device] .name')!.textContent).toBe('iPhone');
  expect((root.querySelector('[data-rename-error]') as HTMLElement).hidden).toBe(true);
});

// Mutation: drop the `why !== null`
// return; the handler is called with a blank name.
test('a blank or long name says D5 and sends nothing', () => {
  const root = document.createElement('div');
  const onRenameDevice = vi.fn();
  renderSettings(root, settingsView(), { ...revoker, onRenameDevice });
  const input = openRename(root);
  const err = root.querySelector('[data-rename-error]') as HTMLElement;
  input.value = '   ';
  (root.querySelector('[data-rename-save]') as HTMLButtonElement).click();
  expect(err.hidden).toBe(false);
  expect(err.textContent).toBe(RENAME_SENTENCE.blank);
  input.value = 'y'.repeat(33);
  (root.querySelector('[data-rename-save]') as HTMLButtonElement).click();
  expect(err.textContent).toBe(RENAME_SENTENCE.too_long);
  expect(onRenameDevice).not.toHaveBeenCalled();
});

// Mutation: never unhide the ring's slot in `showRenameProblem`; the too-long
// name shows no ?.
test('a too-long name puts a ? beside the field, and only then', () => {
  const root = document.createElement('div');
  renderSettings(root, settingsView(), { ...revoker, onRenameDevice: vi.fn() });
  const input = openRename(root);
  const q = root.querySelector('[data-rename-editor] button[data-help="Name"]') as HTMLButtonElement;
  const limit = root.querySelector('[data-rename-editor] [data-help-text="Name"]') as HTMLElement;
  const save = root.querySelector('[data-rename-save]') as HTMLButtonElement;
  expect(q.closest('.help-row')!.contains(input)).toBe(true);
  expect(shown(q)).toBe(false);
  input.value = '   ';
  save.click();
  expect(shown(q)).toBe(false);
  input.value = 'y'.repeat(33);
  save.click();
  expect(shown(q)).toBe(true);
  expect(limit.hidden).toBe(true);
  q.click();
  expect(limit.hidden).toBe(false);
  expect(limit.textContent).toContain('32');
  input.dispatchEvent(new Event('input'));
  expect(shown(q)).toBe(false);
  expect(limit.hidden).toBe(true);
});

// Mutation: drop the `data-rename-refusals` count check; the field reopens
// on the second redraw.
test('a rename_refused opens the field again with its sentence, once', () => {
  const root = document.createElement('div');
  let devices = devicesState();
  renderSettings(root, settingsView({ devices }), revoker);
  devices = renameAsked(devices).state;
  renderSettings(root, settingsView({ devices }), revoker);
  devices = renameRefused(devices, 'too_long').state;
  renderSettings(root, settingsView({ devices }), revoker);
  const editor = root.querySelector('[data-rename-editor]') as HTMLElement;
  expect(editor.hidden).toBe(false);
  expect(root.querySelector('[data-rename-error]')!.textContent).toBe(RENAME_SENTENCE.too_long);
  expect(shown(root.querySelector('[data-rename-editor] button[data-help="Name"]')!)).toBe(true);
  (root.querySelector('[data-rename]') as HTMLButtonElement).click();
  expect(editor.hidden).toBe(true);
  renderSettings(root, settingsView({ devices }), revoker);
  expect(editor.hidden).toBe(true);
  devices = renameRefused(devices, 'blank').state;
  renderSettings(root, settingsView({ devices }), revoker);
  expect(editor.hidden).toBe(false);
  expect(root.querySelector('[data-rename-error]')!.textContent).toBe(RENAME_SENTENCE.blank);
});

// Activity-map redraws must preserve the rename input and focus.
test('a redraw leaves a half-typed name and its focus alone', () => {
  const root = document.createElement('div');
  document.body.appendChild(root);
  renderSettings(root, settingsView(), revoker);
  const input = openRename(root);
  input.value = 'Half';
  input.focus();
  renderSettings(root, settingsView(), revoker);
  expect(root.querySelector('[data-rename-input]')).toBe(input);
  expect(input.value).toBe('Half');
  expect(document.activeElement).toBe(input);
  root.remove();
});

test('every revoke refusal word reads as a device removal', () => {
  const rows: Record<string, string> = {
    self: 'A device cannot remove itself.',
    'unknown-device': 'Device not found. It may already be gone.',
    registry: 'Can’t remove this device from here. Do it on the computer.',
    'peer-shared': 'This device shares an address with another. Remove it on the computer.',
    'helper-unavailable': 'Removing isn’t available here. Nothing changed.',
    'identity-not-removed': 'Removed from the network, but still paired. Finish on the computer.',
    'bad-signature': 'Can’t remove this device from here. Do it on the computer.',
    'not-this-device': 'Can’t remove this device from here. Do it on the computer.',
    'unknown-address': 'Can’t remove this device from here. Do it on the computer.',
    'server-address': 'Can’t remove this device from here. Do it on the computer.',
    'peer-enrolled-after-record': 'Can’t remove this device from here. Do it on the computer.',
    'wg-failed': 'Couldn’t remove this device. Nothing changed.',
    'conf-failed': 'Couldn’t finish removing this device. Finish on the computer.',
  };
  for (const [word, sentence] of Object.entries(rows)) {
    expect(revokeRefusal(word)).toEqual({ sentence });
    expect(revokeRefusalSentence(word)).toBe(sentence);
  }
  expect(revokeRefusal(null)).toEqual({ sentence: 'Couldn’t remove this device.' });
  expect(revokeRefusal('')).toEqual({ sentence: 'Couldn’t remove this device.' });
});

test('an unknown word keeps the generic sentence and carries the word for the ▸', () => {
  expect(revokeRefusal('future-word')).toEqual({ sentence: 'Couldn’t remove this device.', word: 'future-word' });
  const s = revokeAcked(devicesState({ pending: 'b', nonce: 'rv5' }), { nonce: 'rv5', ok: false, reason: 'future-word' }).state;
  expect(s.lastError).toBe('Couldn’t remove this device.');
  expect(s.lastErrorWord).toBe('future-word');
  const known = revokeAcked(devicesState({ pending: 'b', nonce: 'rv6' }), { nonce: 'rv6', ok: false, reason: 'registry' }).state;
  expect(known.lastErrorWord).toBeNull();
  expect(revokeAsked(s, 'b', 'rv7').state.lastErrorWord).toBeNull();
});

test('an unanswered removal asks to check whether the device is gone', () => {
  const silent = revokeUnanswered(devicesState({ pending: 'b', nonce: 'rv2' }), 'rv2').state;
  expect(silent.lastError).toBe('No answer. Open Settings again to see whether the device is gone.');
  expect(silent.lastErrorWord).toBeNull();
});

// Key dismissal by revoke request so it persists through redraws without
// hiding the next request's refusal. Preserve the live-region node for the
// same refusal to avoid repeated screen-reader announcements.
test('a revoke refusal keeps its line across redraws', () => {
  const root = document.createElement('div');
  const devices = revokeAcked(devicesState({ pending: 'b', nonce: 'rv5' }), { nonce: 'rv5', ok: false, reason: 'registry' }).state;
  renderSettings(root, settingsView({ devices }), noop);
  const first = root.querySelector('[data-devices-error]');
  expect(first).not.toBeNull();
  renderSettings(root, settingsView({ devices }), noop);
  expect(root.querySelector('[data-devices-error]')).toBe(first);
  renderSettings(root, settingsView({ devices: { ...devices, lastError: null, lastErrorKey: null } }), noop);
  expect(root.querySelector('[data-devices-error]')).toBeNull();
});

test('a revoke refusal can be put away, and the next one shows again', () => {
  const root = document.createElement('div');
  const refuse = (nonce: string) =>
    revokeAcked(devicesState({ pending: 'b', nonce }), { nonce, ok: false, reason: 'registry' }).state;
  renderSettings(root, settingsView({ devices: refuse('rv3') }), noop);
  (root.querySelector('[data-devices-error] [data-dismiss]') as HTMLElement).click();
  expect(root.querySelector('[data-devices-error]')).toBeNull();
  renderSettings(root, settingsView({ devices: refuse('rv3') }), noop);
  expect(root.querySelector('[data-devices-error]')).toBeNull();
  renderSettings(root, settingsView({ devices: refuse('rv4') }), noop);
  expect(root.querySelector('[data-devices-error]')?.textContent).toBe('Can’t remove this device from here. Do it on the computer.');
});

test('a build with no revoke handler draws no slider at all', () => {
  // Omit a revoke control without its handler rather than display an inert
  // slider that appears to accept the action.
  const root = document.createElement('div');
  renderSettings(root, settingsView(), noop);
  expect(root.querySelectorAll('[data-device]').length).toBe(3);
  expect(root.querySelector('[data-revoke]')).toBeNull();
});

test('a redraw does not take focus off the control the operator is holding', () => {
  // Removing a focused descendant from the document blurs it, even when
  // immediately reinserting the same node. Do not move rows already in place
  // during redraws, or a held control loses focus.
  const root = document.createElement('div');
  document.body.appendChild(root);
  try {
    const v = settingsView();
    renderSettings(root, v, revoker);
    const track = root.querySelector('[data-revoke="b"]') as HTMLElement;
    track.focus();
    expect(document.activeElement).toBe(track);

    renderSettings(root, { ...v }, revoker);
    expect(document.activeElement).toBe(track);
  } finally {
    root.remove();
  }
});


const withOllama = { ...noop, onAskLaunchModels: vi.fn() };
const OLLAMA_ROW = { harness: 'codex', provider: 'ollama' } as const;

function ollamaBrowser(): HTMLElement {
  const root = document.createElement('div');
  renderBrowser(root, { path: '/p', parent: null, entries: [] }, withOllama);
  return root;
}

function chooseOllama(root: HTMLElement): void {
  const row = root.querySelector('[data-harness="codex-ollama"]') as HTMLInputElement;
  row.checked = true;
  row.dispatchEvent(new Event('change'));
}

// Label the Ollama launch row Ollama rather than Codex through Ollama.
test('the Ollama row is drawn only where the app can ask for models', () => {
  const root = document.createElement('div');
  renderBrowser(root, { path: '/p', parent: null, entries: [] }, noop);
  expect(root.querySelector('[data-provider="ollama"]')).toBeNull();
  expect(ollamaBrowser().querySelector('[data-provider="ollama"]')?.closest('label')?.textContent)
    .toBe('Ollama');
});

test('choosing a row asks for its models, every time it is chosen', () => {
  withOllama.onAskLaunchModels.mockClear();
  const root = ollamaBrowser();
  chooseOllama(root);
  expect(withOllama.onAskLaunchModels).toHaveBeenLastCalledWith(OLLAMA_ROW);
  const plain = root.querySelector('[data-harness="codex"]') as HTMLInputElement;
  plain.checked = true;
  plain.dispatchEvent(new Event('change'));
  expect(withOllama.onAskLaunchModels).toHaveBeenLastCalledWith({ harness: 'codex' });
  chooseOllama(root);
  expect(withOllama.onAskLaunchModels).toHaveBeenCalledTimes(3);
});

test('plain Codex launches carry no provider', () => {
  (withOllama.onLaunch as ReturnType<typeof vi.fn>).mockClear();
  const root = ollamaBrowser();
  const plain = root.querySelector('[data-harness="codex"]') as HTMLInputElement;
  plain.checked = true;
  plain.dispatchEvent(new Event('change'));
  (root.querySelector('[data-launch-here]') as HTMLButtonElement).click();
  expect(withOllama.onLaunch).toHaveBeenCalledWith('/p', false, 'codex', '', false);
});

test('with no Ollama answering, or no models, the row offers a sentence and no launch', () => {
  for (const [launchModels, sentence] of [
    [{ row: OLLAMA_ROW, state: 'unreachable' }, 'Ollama is not answering on this computer.'],
    [{ row: OLLAMA_ROW, state: 'models', models: [], recent: [] },
      'Ollama has no models yet. Pull one on this computer first.'],
  ] as const) {
    const view = { path: '/p', parent: null, entries: [] };
    const root = document.createElement('div');
    renderBrowser(root, view, withOllama);
    chooseOllama(root);
    renderBrowser(root, { ...view, launchModels }, withOllama);
    expect(root.querySelector('[data-ollama-models-note]')?.textContent).toBe(sentence);
    expect(root.querySelector('[data-model-wheel]')).toBeNull();
    expect((root.querySelector('[data-launch-here]') as HTMLButtonElement).hidden).toBe(true);
    expect((root.querySelector('[data-create-launch]') as HTMLButtonElement).hidden).toBe(true);
  }
});

test('a session on Ollama is badged Codex · Ollama on the landing, and only that one', () => {
  const root = document.createElement('div');
  const row = (id: string, provider?: 'ollama') => ({
    id, name: id, state: 'running', last_activity: 0, dir: `/w/${id}`, harness: 'codex' as const,
    capabilities: { coordinator: false, can_spawn: false }, origin: 'tunel' as const,
    execution_kind: 'independent' as const, execution_owner_id: id, authority_owner_id: id,
    ...(provider ? { provider } : {}),
  });
  renderWorkspaces(root, groupWorkspaces([row('a', 'ollama'), row('b')] as never), noop, {});
  expect(root.querySelector('[data-resident-meta="a"]')?.textContent).toContain('Codex · Ollama');
  expect(root.querySelector('[data-resident-meta="b"]')?.textContent).not.toContain('Ollama');
});

test('a session on Ollama names it in the banner beside the model', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', session({ dir: '/w/a', harness: 'codex', provider: 'ollama', harnessModel: 'qwen3:0.6b' }), noop);
  expect(root.querySelector('[data-session-context]')?.textContent).toBe('/w/a · Codex · Ollama · qwen3:0.6b');
  renderSession(root, 'm1', session({ dir: '/w/a', harness: 'codex', harnessModel: 'gpt-5' }), noop);
  expect(root.querySelector('[data-session-context]')?.textContent).not.toContain('Ollama');
});

test('the flat list badge reads Codex · Ollama for a row on Ollama', () => {
  expect(harnessBadgeText('codex', 'ollama')).toBe('Codex · Ollama');
  expect(harnessBadgeText('codex')).toBe('Codex');
});

test('choosing the Ollama row again never redraws the previous answer while the new ask is out', () => {
  const view = { path: '/p', parent: null, entries: [] };
  const root = document.createElement('div');
  document.body.append(root);
  renderBrowser(root, view, withOllama);
  chooseOllama(root);
  const old = { row: OLLAMA_ROW, state: 'models', models: [{ id: 'old:1b', label: 'old:1b', place: 'local' }], recent: [] } as const;
  renderBrowser(root, { ...view, launchModels: old }, withOllama);
  expect(root.querySelector('[data-wheel-row="old:1b"]')).not.toBeNull();
  const plain = root.querySelector('[data-harness="codex"]') as HTMLInputElement;
  plain.checked = true;
  plain.dispatchEvent(new Event('change'));
  chooseOllama(root);
  expect(root.querySelector('[data-wheel-row]'), 'the last answer was drawn as the new one').toBeNull();
  expect(root.querySelector('[data-launch-models-slot]')?.textContent).toBe('Loading…');
  root.remove();
});
