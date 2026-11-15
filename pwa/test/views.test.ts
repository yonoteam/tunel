// @vitest-environment jsdom
import { readFileSync } from 'node:fs';
import { test, expect, vi } from 'vitest';
import { renderModelList } from '../src/views/list.js';
import { renderBrowser } from '../src/views/browse.js';
import { renderSession, type SessionState } from '../src/views/session.js';
import { renderWorkspaces } from '../src/views/workspaces.js';
import { harnessBadgeText } from '../src/views/list.js';
import { groupWorkspaces } from '../src/model/workspaces.js';

const noop = {
  onOpenModel: vi.fn(), onBack: vi.fn(), onSend: vi.fn(), onStop: vi.fn(),
  onExpandGap: vi.fn(), onSetNotify: vi.fn(),
  onOpenBrowser: vi.fn(), onBrowse: vi.fn(), onLaunch: vi.fn(), onCloseBrowser: vi.fn(), onResume: vi.fn(),
  onToggleEdit: vi.fn(), onConfirmForget: vi.fn(), onForget: vi.fn(), onApproval: vi.fn(),
  onDraftChanged: vi.fn(),
};

test('one persistent disk warning names the path, free GiB and percent while cleanup remains available', () => {
  const root = document.createElement('div');
  const warnings = [{ kind: 'disk' as const, path: '/work', available_bytes: 15 * 1024 ** 3, total_bytes: 100 * 1024 ** 3, level: 'warning' as const }];
  renderWorkspaces(root, [], noop, { warnings });
  renderWorkspaces(root, [], noop, { warnings });
  expect(root.querySelectorAll('[data-disk-warning]')).toHaveLength(1);
  expect(root.textContent).toContain('/work');
  expect(root.textContent).toContain('15.0 GiB');
  expect(root.textContent).toContain('15.0%');
  expect(root.querySelector('[data-disk-warning] button')).toBeNull();
  expect((root.querySelector('[data-new-resident]') as HTMLButtonElement).disabled).toBe(false);
  renderWorkspaces(root, [], noop, { warnings: [] });
  expect(root.querySelector('[data-disk-warning]')).toBeNull();
});

// The session screen's own tests live in test/views/session.test.ts,
// including the shell-reuse, stop-outcome, and trace-rendering coverage that
// used to be here. The folder button below is here because it is the way into
// the *file explorer*, which is what this file covers on the browse side.

/** Handlers with the explorer wired, as the app has them once a session can
 *  open one. `noop` above deliberately does not carry `onOpenFiles`, which is
 *  the state the last test in this group describes. */
const explorer = { ...noop, onOpenFiles: vi.fn() };

const session = (over: Partial<SessionState> = {}): SessionState => ({
  mode: 'running', stateWord: 'running', frames: [], gap: null, stop: null,
  resume: null, chat: null, ...over,
});

test('an open session offers a way into the files it is working on', () => {
  explorer.onOpenFiles.mockClear();
  const root = document.createElement('div');
  renderSession(root, 'm1', session(), explorer);

  const btn = root.querySelector('[data-open-files]') as HTMLButtonElement;
  expect(btn).toBeTruthy();
  // A real <button>, because `assertTargets` measures nothing else: a div
  // here is a control the 44px rule silently never sees.
  expect(btn.tagName).toBe('BUTTON');
  // In the top bar, after the session's name — the corner the design puts it
  // in. jsdom reports no geometry, so *where on screen* it lands is measured
  // in the device layer; this is the structural half of the same claim.
  const top = root.querySelector('[data-session-top]') as HTMLElement;
  const actions = top.querySelector('[data-session-trailing-actions]') as HTMLElement;
  expect(top.lastElementChild).toBe(actions);
  expect(actions.lastElementChild).toBe(btn);

  // What this layer can honestly assert about a tap. The explorer view does
  // not exist yet, so the outcome available here is that the app was asked to
  // open it *for this session* — the id the button carries and the id it asks
  // with are the same one, which is what a button built in the wrong session's
  // header would fail.
  expect(btn.getAttribute('data-open-files')).toBe('m1');
  btn.click();
  expect(explorer.onOpenFiles).toHaveBeenCalledWith('m1');
});

test('the folder button asks for the session on screen, not the one before it', () => {
  explorer.onOpenFiles.mockClear();
  const root = document.createElement('div');
  renderSession(root, 'alpha', session(), explorer);
  renderSession(root, 'beta', session(), explorer);

  // One session, one way in: the shell is rebuilt for a different model, and a
  // second button left behind by the first would be a second answer to "which
  // directory does this open".
  expect(root.querySelectorAll('[data-open-files]').length).toBe(1);
  const btn = root.querySelector('[data-open-files]') as HTMLButtonElement;
  expect(btn.getAttribute('data-open-files')).toBe('beta');
  btn.click();
  expect(explorer.onOpenFiles).toHaveBeenCalledTimes(1);
  expect(explorer.onOpenFiles).toHaveBeenCalledWith('beta');
});

test('no folder button where there is nothing to open one with', () => {
  const root = document.createElement('div');
  // `noop` carries no `onOpenFiles`: a build whose app has not wired the
  // explorer. A button drawn anyway would be present, tappable and inert,
  // which is the defect this codebase has paid for more than once.
  renderSession(root, 'm1', session(), noop);
  expect(root.querySelector('[data-open-files]')).toBeNull();
});

test('a launch notice on the model list is visible with a status role', () => {
  const root = document.createElement('div');
  renderModelList(root, [], 'live', noop, 'm3 started');
  const notice = root.querySelector('[data-launch-notice]') as HTMLElement;
  expect(notice).toBeTruthy();
  expect(notice.getAttribute('role')).toBe('status');
  expect(notice.textContent).toContain('m3 started');
});

test('the model list renders no notice slot when there is nothing to say', () => {
  const root = document.createElement('div');
  renderModelList(root, [], 'live', noop);
  expect(root.querySelector('[data-launch-notice]')).toBeNull();
});

test('the model list offers a new-session control', () => {
  const root = document.createElement('div');
  renderModelList(root, [], 'live', noop);
  const btn = root.querySelector('[data-new-session]') as HTMLElement;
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
  expect((root.querySelector('[data-browse-path]') as HTMLElement).textContent).toContain('/p');
  // The row itself is a div carrying data-dir; the click target is the
  // .rowhit button inside it, so a button never nests inside a button.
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

// The single-step "up" button is gone in favour of a breadcrumb trail where
// every crumb is a direct jump — see test/views/browse.test.ts, which covers
// crumbsFor and the click behaviour of both the current-directory crumb and
// the ones above it.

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
  expect((root.querySelector('[data-browse-path]') as HTMLElement).textContent).toContain('/p');
});

test('before the first listing arrives, the browser offers no launch control', () => {
  // '' is the placeholder app.ts sets in onOpenBrowser before the server's
  // first 'listing' has come back. Tapping "Launch here" against it used to
  // ask to launch an empty path, which every caller down to the wire refuses
  // with the confusing "a launch must name a directory" — confusing because
  // the user tapped a button that looked like it named somewhere.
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

  // A heartbeat arrives every few seconds and re-renders the whole app. The
  // browser has to survive that: destroying a focused input is what closes the
  // keyboard under the user mid-word.
  renderBrowser(root, {
    path: '/p', parent: null,
    entries: [{ name: 'a', sessions: 0, modified: 0 }, { name: 'b', sessions: 0, modified: 0 }],
  }, noop);

  const after = root.querySelector('[data-new-dir]') as HTMLInputElement;
  expect(after).toBe(input);            // the same element, not a fresh one
  expect(after.value).toBe('half-typed');
  expect(root.querySelectorAll('[data-dir]').length).toBe(2);  // and the listing did refresh
});

test('after navigating, launch here uses the directory now shown', () => {
  const root = document.createElement('div');
  renderBrowser(root, { path: '/p', parent: null, entries: [] }, noop);
  // Reusing the shell must not leave the launch control pointing at the old path.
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
  // Both moved to the settings screen. They were the two permanently-present,
  // permanently-not-urgent things sitting between the app bar and New session,
  // and neither is something anybody acts on while reading a list of sessions.
  const root = document.createElement('div');
  renderModelList(root, [], 'live', noop, undefined, 'tunel-shell-d6edf88c7f04');
  expect(root.querySelector('[data-build-id]')).toBeNull();
  expect(root.querySelector('[data-deploy-enroll]')).toBeNull();
  expect(root.querySelector('[data-masthead]')).toBeNull();
});

test('the gear is drawn even on an empty server, unlike Edit', () => {
  // Edit is withheld where there is nothing to edit, because entering a mode
  // that shows nothing is a control that does nothing. The gear is the
  // opposite case: an empty list is exactly when somebody goes looking for the
  // build id to work out why.
  const root = document.createElement('div');
  renderModelList(root, [], 'live', { ...noop, onOpenSettings: () => {} } as never);
  expect(root.querySelector('[data-open-settings]')).toBeTruthy();
  expect(root.querySelector('[data-edit]')).toBeNull();
});

test('the gear names itself for anyone listening rather than looking', () => {
  const root = document.createElement('div');
  renderModelList(root, [], 'live', { ...noop, onOpenSettings: () => {} } as never);
  const gear = root.querySelector('[data-open-settings]') as HTMLElement;
  expect(gear.tagName).toBe('BUTTON');
  expect(gear.getAttribute('aria-label')).toBe('Settings');
});

test('a build with no settings handler draws no gear, rather than a dead one', () => {
  const root = document.createElement('div');
  renderModelList(root, [], 'live', noop);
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
  // jsdom reports no geometry, so the rule itself is the assertion: an
  // unbreakable path token must be permitted to break, or it overflows.
  expect(notice.className).toContain('browse-notice');
});

test('the refusal notice may break a long path', () => {
  const css = readFileSync('./public/app.css', 'utf8');
  const rule = css.slice(css.indexOf('.browse-notice{'), css.indexOf('.browse-loading{'));
  expect(rule).toContain('overflow-wrap:anywhere');
});

// iOS enlarges text in landscape on its own (text autosizing), and recomputes
// the enlargement only for what it lays out again — so after turning back to
// portrait, text on a screen that was not rebuilt stayed large until the
// operator left it. Opting out on the root is the whole fix; only a phone
// shows the effect (WebKit on Linux does not autosize), so the rule is the
// assertion here.
test('the root opts out of the engine enlarging text in landscape', () => {
  const css = readFileSync('./public/app.css', 'utf8');
  const html = /(?:^|\n)html\{([^}]*)\}/.exec(css)?.[1] ?? '';
  expect(html).toContain('-webkit-text-size-adjust:100%');
  expect(html).toMatch(/(?:^|;)text-size-adjust:100%/);
});


// ---------------------------------------------------------------------------
// The devices group on the settings screen.

import { renderSettings, lastConnected, enrolledLine, renameProblem } from '../src/views/settings.js';
import {
  parseDeviceList, devicesListed, initialDevices, revokeAsked, revokeAcked, revokeUnanswered, revokeRefusalSentence,
  renameAsked, renameRefused,
} from '../src/model/devices.js';
import { SLIDE_THRESHOLD } from '../src/views/slider.js';

/** The rows as the server composes them: `this_one` and `revocable` are its
 *  judgements and are never recomputed here, so the fixture states them the
 *  way `device_list` does rather than deriving them. */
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

/** Handlers with the revoke wired, as the app has them. `noop` above
 *  deliberately does not carry `onRevoke`, which is the state the last test in
 *  this group describes: no handler, no control — never a slider that slides
 *  and does nothing. */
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
  expect(root.querySelector('[data-settings-back]')?.textContent).toBe('‹ Workspaces');
});

test('the deploy key help says what it is for in plain words', () => {
  const root = document.createElement('div');
  renderSettings(root, settingsView(), revoker);
  expect(root.textContent).toContain('A deploy key approves Tunel updates from this device.');
  expect(root.textContent).not.toContain('lets this phone');
});

test('the devices group lists every device and marks the one in your hand', () => {
  const root = document.createElement('div');
  renderSettings(root, settingsView(), revoker);

  const rows = Array.from(root.querySelectorAll('[data-device]')) as HTMLElement[];
  expect(rows.map((r) => r.getAttribute('data-device'))).toEqual(['a', 'b', 'c']);
  expect(rows[0]!.querySelector('.name')?.textContent).toBe('iPhone');
  // D4: the quieter second line, the UTC enrolment day and the fingerprint.
  expect(rows[0]!.querySelector('[data-enrolled]')?.textContent).toBe('Enrolled 1 August 2026 · aaaabbbbccccdddd');
  // D2: the device in hand says so, and is the one row with Rename, drawn as
  // the landing's Edit button.
  expect(rows[0]!.querySelector('[data-this-one]')?.textContent).toBe('This device');
  const rename = rows[0]!.querySelector('[data-rename]') as HTMLButtonElement;
  expect(rename.textContent).toBe('Rename');
  expect(rename.className).toBe('home-edit-button');
  expect(root.querySelectorAll('[data-rename]').length).toBe(1);
  // D3: every other row says when it last connected.
  expect((rows[0]!.querySelector('[data-last-connected]') as HTMLElement).hidden).toBe(true);
  expect(rows[1]!.querySelector('[data-last-connected]')?.textContent).toBe('Last connected today');
  expect(rows[2]!.querySelector('[data-last-connected]')?.textContent).toBe('Last connection unknown');

  // The phone in the operator's hand is marked, and is offered no control at
  // all — absent, not disabled.
  expect(rows[0]!.querySelector('[data-this-one]')).not.toBeNull();
  expect(rows[0]!.querySelector('[data-revoke]')).toBeNull();

  // Exactly one row can be revoked from here, and it is the one the server
  // said so about.
  const sliders = Array.from(root.querySelectorAll('[data-revoke]')) as HTMLElement[];
  expect(sliders.map((s) => s.getAttribute('data-revoke'))).toEqual(['b']);
  // D8, and no caption under it.
  expect(sliders[0]!.querySelector('.slider-label')?.textContent).toBe('Slide to remove this device');
  expect(sliders[0]!.textContent).not.toContain('tunnel peer');
  // The knob is what a finger presses, and `assertTargets` measures it only
  // through the `data-tap` opt-in the slider puts there.
  expect(sliders[0]!.querySelector('[data-slider-knob][data-tap]')).not.toBeNull();
});

// D7: the desk note is not drawn, by the operator's ruling. Mutation: draw
// `row.note` in the 'none' tail; the text assertion fails.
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
  // Present and wired, not merely present: a control that renders and fires
  // nothing passes every assertion above this one.
  const root = document.createElement('div');
  const onRevoke = vi.fn();
  renderSettings(root, settingsView(), { ...noop, onRevoke });

  const track = root.querySelector('[data-revoke="b"]') as HTMLElement;
  track.dispatchEvent(new window.KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
  expect(onRevoke).toHaveBeenCalledWith('b');
  expect(onRevoke).toHaveBeenCalledTimes(1);
});

test('re-rendering with the same devices patches the rows rather than rebuilding them', () => {
  // The carry-forward rule this screen is built on: a row holding a gesture
  // mid-slide must survive the redraw that every activity map triggers.
  const root = document.createElement('div');
  const v = settingsView();
  renderSettings(root, v, revoker);
  const before = root.querySelector('[data-device="b"]');
  const beforeSlider = root.querySelector('[data-revoke="b"]');
  // A null-to-null comparison passes with the slot never rendered at all.
  expect(before).not.toBeNull();
  expect(beforeSlider).not.toBeNull();

  renderSettings(root, { ...v }, revoker);
  expect(root.querySelector('[data-device="b"]')).toBe(before);
  // The control itself, not only its row: a rebuilt slider is one taken out
  // from under a finger halfway along it.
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
  expect(err.textContent).toBe('Revoking isn’t available here. Nothing was taken away.');
});

// The j table's two settings rows, verbatim.
test('the settings screen says what the devices and the build are, in a line each', () => {
  const root = document.createElement('div');
  renderSettings(root, settingsView(), noop);
  expect(root.textContent).toContain('Devices paired with this server.');
  expect(root.textContent).not.toContain('Phones paired');
  expect(root.textContent).toContain('Version on this phone.');
  expect(root.textContent).not.toMatch(/tunnel peer|enrolled on this server|does not seem to have landed/);
});

// D3 at fixed clocks, against the phone's own calendar.
test('the last connection is today, yesterday, a day and month, or unknown', () => {
  const now = new Date(2026, 10, 9, 0, 30).getTime();
  expect(lastConnected(new Date(2026, 10, 9, 0, 1).getTime(), now)).toBe('Last connected today');
  expect(lastConnected(new Date(2026, 10, 8, 23, 59).getTime(), now)).toBe('Last connected yesterday');
  expect(lastConnected(new Date(2026, 10, 8, 0, 0).getTime(), now)).toBe('Last connected yesterday');
  expect(lastConnected(new Date(2026, 10, 7, 23, 59).getTime(), now)).toBe('Last connected 7 November');
  expect(lastConnected(new Date(2026, 7, 23, 12).getTime(), now)).toBe('Last connected 23 August');
  // Across a month boundary, yesterday is still yesterday.
  expect(lastConnected(new Date(2026, 9, 31, 20).getTime(), new Date(2026, 10, 1, 9).getTime()))
    .toBe('Last connected yesterday');
  // A server clock ahead of the phone's is still today, not a future date.
  expect(lastConnected(now + 3_600_000, now)).toBe('Last connected today');
  expect(lastConnected(0, now)).toBe('Last connection unknown');
});

test('the enrolment line is the UTC day, spelled out, and the fingerprint', () => {
  expect(enrolledLine({ enrolled_at: Date.UTC(2026, 7, 16, 23, 30), fingerprint: '3f3dc58b5cfe4e06' }))
    .toBe('Enrolled 16 August 2026 · 3f3dc58b5cfe4e06');
});

// D5: what a name may be, counted as the server counts it.
test('a name is refused blank or past 32 characters, counted by code point', () => {
  expect(renameProblem('')).toBe('Enter a name.');
  expect(renameProblem('x'.repeat(32))).toBeNull();
  expect(renameProblem('x'.repeat(33))).toBe('Use at most 32 characters.');
  // 32 emoji are 64 UTF-16 units but 32 characters, as the server counts.
  expect(renameProblem('\u{1F600}'.repeat(32))).toBeNull();
});

function openRename(root: HTMLElement): HTMLInputElement {
  (root.querySelector('[data-rename]') as HTMLButtonElement).click();
  return root.querySelector('[data-rename-input]') as HTMLInputElement;
}

// Rename opens a name field with Save, starting from the stored name, and
// sends the trimmed name. Mutation: send `input.value` untrimmed; the call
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

// With no link the rename went nowhere: the field stays open with the typed
// name and the row keeps its old one. Mutation: close the editor before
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

// D5 caught on the phone: nothing is sent. Mutation: drop the `why !== null`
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
  expect(err.textContent).toBe('Enter a name.');
  input.value = 'y'.repeat(33);
  (root.querySelector('[data-rename-save]') as HTMLButtonElement).click();
  expect(err.textContent).toBe('Use at most 32 characters.');
  expect(onRenameDevice).not.toHaveBeenCalled();
});

// The server's refusal opens the field again with its sentence, once. A
// redraw with the same refusal leaves a field the operator closed closed.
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
  expect(root.querySelector('[data-rename-error]')!.textContent).toBe('Use at most 32 characters.');
  (root.querySelector('[data-rename]') as HTMLButtonElement).click();
  expect(editor.hidden).toBe(true);
  renderSettings(root, settingsView({ devices }), revoker);
  expect(editor.hidden).toBe(true);
  devices = renameRefused(devices, 'blank').state;
  renderSettings(root, settingsView({ devices }), revoker);
  expect(editor.hidden).toBe(false);
  expect(root.querySelector('[data-rename-error]')!.textContent).toBe('Enter a name.');
});

// A half-typed name survives the redraws every activity map triggers.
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

// Every refusal the revoke can meet, in the operator's words: no "server",
// and the ones that need the desk say so.
test('a revoke refusal says what happened and what to do, without the server in it', () => {
  for (const word of ['self', 'unknown-device', 'registry', 'peer-shared', 'helper-unavailable', 'identity-not-removed']) {
    expect(revokeRefusalSentence(word)).not.toMatch(/server|enrolment|peer/i);
  }
  expect(revokeRefusalSentence(null)).toBe('Revoke refused.');
  expect(revokeRefusalSentence('surprise')).toBe('Revoke refused (surprise).');
  expect(revokeRefusalSentence('registry')).toMatch(/at the desk/);
  const silent = revokeUnanswered(devicesState({ pending: 'b', nonce: 'rv2' }), 'rv2').state;
  expect(silent.lastError).toBe('No answer. Open Settings again to see whether the phone is gone.');
});

// The operator's (a): the red line carries the ×, keyed by the revoke it
// answers. Putting it away survives the redraw every activity map brings, and
// the next revoke's answer shows again.
// A live region rebuilt is a live region re-announced: the same refusal on the
// next activity map keeps its node.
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
  expect(root.querySelector('[data-devices-error]')?.textContent).toBe('Can’t revoke this phone from here. Do it at the desk.');
});

test('a build with no revoke handler draws no slider at all', () => {
  // Present, slidable and inert is the defect this codebase has paid for more
  // than once. A build that has not wired the handler has no control instead.
  const root = document.createElement('div');
  renderSettings(root, settingsView(), noop);
  expect(root.querySelectorAll('[data-device]').length).toBe(3);
  expect(root.querySelector('[data-revoke]')).toBeNull();
});

test('a redraw does not take focus off the control the operator is holding', () => {
  // The rule this whole screen is built on, stated where it can fail: every
  // engine blurs a focused descendant the instant its node leaves the
  // document, even for one synchronous instant, even when the very next line
  // puts the identical node straight back. So a row is moved only when it is
  // not already where it belongs.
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

/* ---------------------------------------------------------------------------
 * Codex on Ollama: the launch row, its model list, the badge and the banner
 * ------------------------------------------------------------------------- */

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

// The operator: "when launching Ollama, the “Codex through Ollama” could be
// simplified to “Ollama”"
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
