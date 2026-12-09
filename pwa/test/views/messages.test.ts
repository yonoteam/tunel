// @vitest-environment jsdom
// Messages: a red message has one icon at its start and one dismissal at its
// end, a progress line is neutral, Busy is grey, and the conversation's own
// records are grey with neither. Geometry (the spacing against the reference
// message) is measured in WebKit by `test/device/stories-messages.test.ts`.
import { test, expect, vi } from 'vitest';
import { renderBrowser } from '../../src/views/browse.js';
import { renderFiles, type FilesView } from '../../src/views/files.js';
import { renderAppFrame } from '../../src/views/app-frame.js';
import { renderForgetStatus, forgetBannerClass } from '../../src/views/list.js';
import { statusDot, dotKind } from '../../src/views/status-dot.js';
import { toneIcon, message, withToneIcon, dismissible } from '../../src/views/parts.js';
import { renderDeployStatus } from '../../src/views/deploy.js';
import { renderRootCard } from '../../src/views/root-card.js';
import type { ActivityRow } from '../../src/model/types.js';

const NOW = 1_700_000_000_000;
const browserH = {
  onOpenModel: vi.fn(), onBack: vi.fn(), onBrowse: vi.fn(), onLaunch: vi.fn(),
  onCloseBrowser: vi.fn(), onOpenBrowser: vi.fn(),
};
const browseView = {
  path: '/home/op/Programs', parent: '/home/op', root: '/home/op', entries: [],
};

function expectRedMessage(line: HTMLElement, label: string): void {
  expect(line.classList.contains('statusbanner'), `${label}: the message box`).toBe(true);
  expect(line.classList.contains('is-halt'), `${label}: red`).toBe(true);
  expect(line.querySelectorAll(':scope > svg.i'), `${label}: one icon`).toHaveLength(1);
  expect(line.firstElementChild!.tagName.toLowerCase(), `${label}: the icon first`).toBe('svg');
  expect(line.querySelectorAll('[data-dismiss]'), `${label}: one dismissal`).toHaveLength(1);
  expect(line.lastElementChild!.hasAttribute('data-dismiss'), `${label}: the dismissal last`).toBe(true);
}

// Mutation: draw a progress line as a refusal (drop the tone check in browse.ts).
test('a launch in progress is the neutral line and a refusal is the red message', () => {
  const root = document.createElement('div');
  renderBrowser(root, { ...browseView, notice: 'progress words', noticeTone: 'progress' } as never, browserH as never, NOW);
  const progress = root.querySelector('[data-browse-notice]') as HTMLElement;
  expect(progress.classList.contains('browse-notice')).toBe(true);
  expect(progress.querySelector('svg')).toBeNull();
  expect(progress.querySelector('[data-dismiss]')).toBeNull();

  renderBrowser(root, { ...browseView, notice: 'refusal words', noticeTone: 'refusal' } as never, browserH as never, NOW);
  expectRedMessage(root.querySelector('[data-browse-notice]') as HTMLElement, 'launch refusal');
});

test('a dismissed launch refusal stays away on redraw and returns when the same words come again', () => {
  const root = document.createElement('div');
  const refused = { ...browseView, notice: 'same words', noticeTone: 'refusal' } as never;
  renderBrowser(root, refused, browserH as never, NOW);
  (root.querySelector('[data-browse-notice] [data-dismiss]') as HTMLElement).click();
  renderBrowser(root, refused, browserH as never, NOW);
  expect(root.querySelector('[data-browse-notice]'), 'a redraw keeps it dismissed').toBeNull();
  renderBrowser(root, { ...browseView, notice: 'again', noticeTone: 'progress' } as never, browserH as never, NOW);
  renderBrowser(root, refused, browserH as never, NOW);
  expect(root.querySelector('[data-browse-notice]'), 'a new attempt with the same words shows').not.toBeNull();
});

const filesH = new Proxy({}, { get: () => vi.fn() }) as never;
const filesView = (over: Partial<FilesView> = {}): FilesView => ({
  modelId: 'm1', path: 'src', entries: [], ...over,
});

// Mutation: build the explorer error as the old `hint is-halt` line.
test('an explorer error is the red message with one icon and one dismissal', () => {
  const root = document.createElement('div');
  document.body.appendChild(root);
  renderFiles(root, filesView({ error: 'refused words' }), filesH);
  expectRedMessage(root.querySelector('[data-files-error]') as HTMLElement, 'explorer error');
});

// Mutation: build the app source error as the old `hint is-halt` line with inline styles.
test('an app source read error is the same red message as the explorer error', () => {
  const root = document.createElement('div');
  document.body.appendChild(root);
  renderAppFrame(root, {
    modelId: 'm1', path: 'site/index.html', screen: 's1', openNonce: 'o1', generation: 1,
    from: { kind: 'files' }, source: { error: 'refused words' },
  } as never, filesH, 'https://10.7.0.1:8443/');
  const line = root.querySelector('[data-app-source-error]') as HTMLElement;
  expectRedMessage(line, 'app source error');
  expect(line.getAttribute('style'), 'geometry in classes, not inline').toBeNull();
  expect(line.querySelectorAll('[style]'), 'no inline styles inside it').toHaveLength(0);
});

test('the reader refusing a whole file is the red message', () => {
  const root = document.createElement('div');
  document.body.appendChild(root);
  renderFiles(root, filesView({
    file: { path: 'src/a.bin', windows: [], total: 10, refused: 'not_text' } as never,
  } as never), filesH);
  expectRedMessage(root.querySelector('[data-reader-refused]') as HTMLElement, 'reader refusal');
});

// Mutation: let `forgetBannerClass` return is-halt for busy.
test('Busy is grey with no dismissal, and a removal nobody answered is red with one warning icon', () => {
  const busy = renderForgetStatus({ modelId: 'm', state: 'acknowledged', result: 'busy' } as never, 'x');
  expect(forgetBannerClass({ modelId: 'm', state: 'acknowledged', result: 'busy' } as never)).toBe('is-pending');
  expect(busy.classList.contains('is-halt')).toBe(false);
  expect(busy.querySelectorAll('svg')).toHaveLength(1);
  expect(busy.querySelector('[data-dismiss]')).toBeNull();

  const noAnswer = renderForgetStatus({ modelId: 'm', state: 'unacknowledged' } as never, 'x');
  const kept = dismissible(noAnswer, 'messages-test:no-answer')!;
  expectRedMessage(kept, 'removal with no answer');
  // The same warning icon a refusal has, not a cross beside the cross dismissal.
  expect(kept.firstElementChild!.innerHTML).toBe(toneIcon('halt').innerHTML);
});

test('one icon helper draws the icon of each tone and never a second one', () => {
  const marks = (['halt', 'ok', 'pending'] as const).map((t) => toneIcon(t).innerHTML);
  expect(new Set(marks).size).toBe(3);
  const line = message('ok', 'words');
  withToneIcon(line);
  expect(line.querySelectorAll('svg')).toHaveLength(1);
  const bare = document.createElement('div');
  bare.className = 'statusbanner is-halt';
  withToneIcon(bare);
  withToneIcon(bare);
  expect(bare.querySelectorAll('svg')).toHaveLength(1);
  expect(bare.firstElementChild!.innerHTML).toBe(toneIcon('halt').innerHTML);
});

const child = (over: Partial<ActivityRow>): ActivityRow =>
  ({ id: 'c', name: 'c', state: 'running', origin: 'native', execution_kind: 'native', ...over }) as ActivityRow;

// Mutation: let a completed sub-agent fall through to 'failed'.
test('a finished dot is neither the unknown ring nor the red of Failed', () => {
  const finished = statusDot(child({ native_state: 'completed' }));
  const failed = statusDot(child({ native_state: 'failed' }));
  const unknown = statusDot(child({ native_state: 'unknown' }));
  expect(dotKind(child({ native_state: 'completed' }))).toBe('finished');
  expect(new Set([finished.className, failed.className, unknown.className]).size).toBe(3);
  expect(finished.textContent).toBe('Finished');
  expect(failed.textContent).toBe('Failed');
});

// Mutation: drop `withToneIcon` from the deploy result.
test('deploy and root banners carry the icon of their tone, once', () => {
  const dr = (outcome: string) => renderDeployStatus(
    { request_id: 'r', serial: 1, outcome, message: '' } as never)!.querySelector('[data-deploy-result]') as HTMLElement;
  const icons = new Map<string, string>();
  for (const [outcome, tone] of [['awaiting_commit', 'pending'], ['installed', 'ok'], ['rolled_back', 'halt']] as const) {
    const banner = dr(outcome);
    expect(banner.querySelectorAll(':scope > svg'), outcome).toHaveLength(1);
    expect(banner.firstElementChild!.innerHTML, outcome).toBe(toneIcon(tone).innerHTML);
    icons.set(tone, banner.firstElementChild!.innerHTML);
  }
  expect(icons.size).toBe(3);

  const card = { request_id: 'rr-1', argv: ['/usr/bin/id'], cwd: '/', requested_at: 1, expires_at: 2 };
  const sent = renderRootCard(card as never, { card, approvalSent: true } as never, {} as never, null)
    .querySelector('[data-root-checking]') as HTMLElement;
  expect(sent.firstElementChild!.innerHTML).toBe(toneIcon('pending').innerHTML);
  const notSent = renderRootCard(card as never, { card, notSent: 'x' } as never, {} as never, null)
    .querySelector('[data-root-not-sent]') as HTMLElement;
  expectRedMessage(notSent, 'root not sent');
});

test('every PIN box masks what is typed and keeps the numeric keypad', async () => {
  const { pinBox } = await import('../../src/views/deploy.js');
  const { input } = pinBox({ pinMarker: 'data-x-pin', goMarker: 'data-x-go', goLabel: 'Go' });
  expect(input.type).toBe('password');
  expect(input.getAttribute('inputmode')).toBe('numeric');
});
