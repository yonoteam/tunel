// @vitest-environment jsdom
// @vitest-environment-options {"url":"https://10.7.0.1:8443/"}
//
// The app screen: a page, or a folder's `tunel-app.toml`, tapped in the
// explorer, opened as an app and framed on its own origin under a back bar,
// with the App switch at the bar's right: on shows the app, off reads the
// tapped file in the one reader.
//
// Four layers, each tested where it lives: the connection (signing, the
// deadline, correlation, the boundary's refusal), the navigation model (which
// answer belongs to which open), the views (the frame, its sandbox, the words),
// and the app itself through `run()` with only the connection mocked (the way
// in from the explorer, Back, and the automatic reopens). The page's own
// address is set above so the frame's origin check sees what a phone sees.
import { test, expect, vi, beforeEach, afterEach, describe } from 'vitest';
import { readFileSync } from 'node:fs';
import path from 'node:path';
import 'fake-indexeddb/auto';
import type { ConnEvent, Transport } from '../src/conn.js';
import { generateDeviceKeys } from '../src/identity.js';
import { TraceCache } from '../src/cache.js';
import { PROTO_V, type Frame } from '../src/wire.js';
import { modelsFrame } from './helpers/app-frames.js';
import type { ModelRow } from '../src/views/types.js';
import { renderFiles, type FilesHandlers, type FilesView } from '../src/views/files.js';
import {
  renderAppFrame, isFramableAppOrigin, APP_SANDBOX, APP_PORT_LO, APP_PORT_HI,
} from '../src/views/app-frame.js';
import { APP_REFUSAL_SENTENCE, type AppRefusal } from '../src/model/refusals.js';
import {
  initialNavigation, openApp, reopenApp, appOpenSent, appReady, appRefused, appBoundaryRefused,
  appUnanswered, closeApp, openFiles, openAppSource, closeAppSource, fileListing, fileWindow,
  readWindow, readJump, readReleased, readerIdle, readUnanswered, filesError, openPath,
} from '../src/model/navigation.js';
import type { AppScreenState, NavigationState, Transition } from '../src/model/types.js';

const HERE = 'https://10.7.0.1:8443/';
const ORIGIN = 'https://10.7.0.1:8600';
const SCREEN = 'ab'.repeat(16);

// ---------------------------------------------------------------------------
// The connection is mocked for the app-level tests below; the connection's own
// tests reach the real one through `importActual`.

const mocks = vi.hoisted(() => ({
  onCb: undefined as ((e: ConnEvent) => void) | undefined,
  opens: [] as { modelId: string; path: string; screen: string; nonce: string }[],
  closes: [] as { modelId: string; path: string; screen: string }[],
  previews: [] as { modelId: string; path: string }[],
  reads: [] as { modelId: string; path: string; offset?: number }[],
  resolves: [] as { modelId: string; candidates: readonly string[]; nonce: string }[],
  resolveMode: 'sent' as 'sent' | 'false' | 'throw',
}));

vi.mock('../src/conn.js', async () => {
  const actual = await vi.importActual<typeof import('../src/conn.js')>('../src/conn.js');
  return {
    ...actual,
    Conn: class {
      on(cb: (e: ConnEvent) => void): void { mocks.onCb = cb; }
      resume(): Promise<void> { return Promise.resolve(); }
      subscribe(): void {}
      setPushSubscription(): void {}
      sendChat(): string { return ''; }
      sendStop(): string { return ''; }
      sendResume(): string { return ''; }
      sendBrowse(): void {}
      sendLaunch(): string { return ''; }
      sendForget(): string { return 'n1'; }
      sendRead(modelId: string, path: string, offset?: number): string {
        mocks.reads.push({ modelId, path, ...(offset !== undefined ? { offset } : {}) });
        return 'r1';
      }
      sendResolvePaths(modelId: string, candidates: readonly string[], nonce: string): boolean {
        mocks.resolves.push({ modelId, candidates: [...candidates], nonce });
        if (mocks.resolveMode === 'throw') throw new Error('send failed');
        return mocks.resolveMode !== 'false';
      }
      sendPreview(modelId: string, path: string): string {
        mocks.previews.push({ modelId, path });
        return 'p1';
      }
      sendOpenApp(modelId: string, path: string, screen: string): string {
        const nonce = `o${mocks.opens.length + 1}`;
        mocks.opens.push({ modelId, path, screen, nonce });
        return nonce;
      }
      sendCloseApp(modelId: string, path: string, screen: string): void {
        mocks.closes.push({ modelId, path, screen });
      }
      hasPendingForget(): boolean { return false; }
      expandGap(): void {}
      dispose(): void {}
    },
  };
});

async function realConn(opts: { appOpenTimeoutMs?: number } = {}) {
  const { Conn } = await vi.importActual<typeof import('../src/conn.js')>('../src/conn.js');
  const sent: Uint8Array[] = [];
  const t: Transport = {
    send: (x) => { sent.push(x as Uint8Array); },
    onBinary: () => {}, onText: () => {}, onClose: () => {}, close: () => {},
  };
  const conn = new Conn({
    keys: generateDeviceKeys(), cache: new TraceCache(16), connect: () => t, now: () => 1234, ...opts,
  });
  // A session that encrypts nothing, so what goes out can be read back.
  const anyConn = conn as unknown as {
    session: unknown; transport: unknown; onTransport(b: Uint8Array): void;
  };
  anyConn.session = { encrypt: (b: Uint8Array) => b, decrypt: (b: Uint8Array) => b };
  anyConn.transport = t;
  const events: ConnEvent[] = [];
  conn.on((e) => events.push(e));
  const frames = (): Frame[] => sent
    .map((b) => JSON.parse(new TextDecoder().decode(b)) as { op: string; frame?: Frame })
    .filter((m) => m.op === 'send_frame').map((m) => m.frame!);
  const deliver = (frame: Partial<Frame> & { type: string; body: unknown }): void => {
    const full: Frame = {
      v: PROTO_V, channel: 'control', seq: 0, ts: 4, content_type: 'application/json', ...frame,
    } as Frame;
    anyConn.onTransport(new TextEncoder().encode(JSON.stringify({ op: 'frame', frame: full })));
  };
  return { conn, events, frames, deliver };
}

// ---------------------------------------------------------------------------
// Model helpers: an app screen opened from the explorer, its sends recorded.

function opened(nonce = 'n1'): NavigationState {
  const files = openFiles(initialNavigation, 'm1', 'Programs/yearly').state;
  const t = openApp(files, 'm1', 'Programs/yearly', SCREEN);
  return appOpenSent(t.state, SCREEN, nonce);
}

function ready(s: NavigationState, nonce: string, started: boolean): NavigationState {
  return appReady(s, {
    kind: 'app-ready', modelId: 'm1', path: 'Programs/yearly', nonce,
    name: 'yearly', origin: ORIGIN, started,
  }).state;
}

const view = (over: Partial<AppScreenState> = {}): AppScreenState => ({
  modelId: 'm1', path: 'Programs/yearly', screen: SCREEN, openNonce: 'n1',
  generation: 1, returnTo: 'files', name: 'yearly', origin: ORIGIN, ...over,
});

/** Counts every assignment to a frame's `src`, whichever way it is written,
 *  and the order in which the sandbox and the source were set. */
function watchFrames(): { srcSets: () => number; order: string[]; restore: () => void } {
  const order: string[] = [];
  let sets = 0;
  const real = document.createElement.bind(document);
  const spy = vi.spyOn(document, 'createElement').mockImplementation(((tag: string, o?: ElementCreationOptions) => {
    const node = real(tag, o);
    if (tag.toLowerCase() !== 'iframe') return node;
    const setAttribute = node.setAttribute.bind(node);
    node.setAttribute = (name: string, value: string) => {
      if (name === 'sandbox' || name === 'src') order.push(name);
      if (name === 'src') sets += 1;
      setAttribute(name, value);
    };
    Object.defineProperty(node, 'src', {
      configurable: true,
      get: () => node.getAttribute('src') ?? '',
      set: (v: string) => { order.push('src'); sets += 1; setAttribute('src', v); },
    });
    return node;
  }) as typeof document.createElement);
  return { srcSets: () => sets, order, restore: () => spy.mockRestore() };
}

function mount(): HTMLElement {
  const root = document.createElement('div');
  document.body.appendChild(root);
  return root;
}

const noClose = {
  onCloseApp: () => {}, onOpenAppSource: () => {}, onCloseAppSource: () => {},
  onReadWindow: () => {}, onReaderIdle: () => {}, onJumpTo: () => {},
};

beforeEach(() => {
  mocks.onCb = undefined;
  mocks.opens = [];
  mocks.closes = [];
  mocks.previews = [];
  mocks.reads = [];
  mocks.resolves = [];
  mocks.resolveMode = 'sent';
});

// ---------------------------------------------------------------------------
// The frame.

describe('the frame', () => {
  test('the_frame_is_sandboxed_exactly_and_never_top_navigates', () => {
    const root = mount();
    renderAppFrame(root, view(), noClose, HERE);
    const frame = root.querySelector('iframe[data-app-frame]') as HTMLIFrameElement;
    expect(frame).not.toBeNull();
    const tokens = (frame.getAttribute('sandbox') ?? '').split(/\s+/).filter(Boolean).sort();
    expect(tokens).toEqual([
      'allow-downloads', 'allow-forms', 'allow-modals', 'allow-popups', 'allow-same-origin', 'allow-scripts',
    ]);
    expect(tokens.some((t) => t.startsWith('allow-top-navigation'))).toBe(false);
    expect(APP_SANDBOX.includes('top-navigation')).toBe(false);
    expect(frame.getAttribute('src')).toBe(`${ORIGIN}/`);
  });

  test('the_sandbox_is_written_before_src', () => {
    const w = watchFrames();
    try {
      renderAppFrame(mount(), view(), noClose, HERE);
      expect(w.order[0]).toBe('sandbox');
      expect(w.order).toContain('src');
      expect(w.order.indexOf('sandbox')).toBeLessThan(w.order.indexOf('src'));
    } finally {
      w.restore();
    }
  });

  test('an_origin_outside_the_app_range_gets_no_frame', () => {
    const refused = [
      `https://10.7.0.1:${APP_PORT_LO - 1}`,
      `https://10.7.0.1:${APP_PORT_HI + 1}`,
      'http://10.7.0.1:8600',
      'https://10.7.0.2:8600',
      'https://10.7.0.1',
      'https://10.7.0.1:8600/elsewhere',
      'not a url',
    ];
    for (const origin of refused) {
      expect(isFramableAppOrigin(origin, HERE), origin).toBe(false);
      const root = mount();
      renderAppFrame(root, view({ origin }), noClose, HERE);
      expect(root.querySelector('iframe'), origin).toBeNull();
      expect(root.querySelector('[data-app-status]')?.textContent).toContain(
        "This app's address is not one tunel opens.");
    }
    expect(isFramableAppOrigin(`https://10.7.0.1:${APP_PORT_LO}`, HERE)).toBe(true);
    expect(isFramableAppOrigin(`https://10.7.0.1:${APP_PORT_HI}`, HERE)).toBe(true);
  });

  // S8: the sandbox grants `allow-same-origin`, so tunel's own origin framed
  // under it would hand an app the device's keys. Checked with tunel itself on
  // a port inside the range, so the own-origin rule is what refuses it.
  test('tunel_s_own_origin_gets_no_frame', () => {
    const here = 'https://10.7.0.1:8600/';
    expect(isFramableAppOrigin('https://10.7.0.1:8600', here)).toBe(false);
    const root = mount();
    renderAppFrame(root, view({ origin: 'https://10.7.0.1:8600' }), noClose, here);
    expect(root.querySelector('iframe')).toBeNull();
    expect(isFramableAppOrigin('https://10.7.0.1:8443', HERE)).toBe(false);
  });

  test('a_heartbeat_render_keeps_the_frame_node_and_its_src', () => {
    const w = watchFrames();
    try {
      const root = mount();
      renderAppFrame(root, view(), noClose, HERE);
      const first = root.querySelector('iframe');
      renderAppFrame(root, view(), noClose, HERE);
      renderAppFrame(root, view(), noClose, HERE);
      expect(root.querySelector('iframe')).toBe(first);
      expect(w.srcSets()).toBe(1);
      expect(first!.getAttribute('src')).toBe(`${ORIGIN}/`);
    } finally {
      w.restore();
    }
  });

  test('started_true_reloads_the_frame_started_false_does_not', () => {
    const w = watchFrames();
    try {
      const root = mount();
      let s = ready(opened('n1'), 'n1', true);
      renderAppFrame(root, s.app!, noClose, HERE);
      const node = root.querySelector('iframe');
      expect(w.srcSets()).toBe(1);

      // Already running: the frame keeps what it has.
      s = appOpenSent(reopenApp(s).state, SCREEN, 'n2');
      renderAppFrame(root, s.app!, noClose, HERE);
      s = ready(s, 'n2', false);
      renderAppFrame(root, s.app!, noClose, HERE);
      expect(w.srcSets()).toBe(1);

      // Started afresh: the same node loads again.
      s = appOpenSent(reopenApp(s).state, SCREEN, 'n3');
      s = ready(s, 'n3', true);
      renderAppFrame(root, s.app!, noClose, HERE);
      expect(w.srcSets()).toBe(2);
      expect(root.querySelector('iframe')).toBe(node);
    } finally {
      w.restore();
    }
  });
});

// ---------------------------------------------------------------------------
// The words.

describe('the words', () => {
  test('each_refusal_reason_shows_its_sentence', () => {
    for (const [reason, sentence] of Object.entries(APP_REFUSAL_SENTENCE)) {
      const detail = reason === 'bad-manifest' ? 'command must not be empty' : undefined;
      let s = opened('n1');
      s = appRefused(s, {
        kind: 'app-refused', modelId: 'm1', path: 'Programs/yearly', nonce: 'n1',
        reason: reason as AppRefusal, ...(detail !== undefined ? { detail } : {}),
      }).state;
      const root = mount();
      renderAppFrame(root, s.app!, noClose, HERE);
      const line = root.querySelector('[data-app-status]') as HTMLElement;
      expect(line, reason).not.toBeNull();
      expect(line.getAttribute('data-app-state')).toBe('refused');
      expect(line.textContent).toBe(sentence.replace('{detail}', detail ?? ''));
      expect(root.querySelector('iframe')).toBeNull();
      // Red, so it carries the 44px ×, and the × puts it away for good.
      const dismiss = line.querySelector('[data-dismiss]') as HTMLElement;
      expect(dismiss, reason).not.toBeNull();
      dismiss.click();
      renderAppFrame(root, s.app!, noClose, HERE);
      expect(root.querySelector('[data-app-status]'), reason).toBeNull();
    }
    expect(APP_REFUSAL_SENTENCE['bad-manifest']).toContain('{detail}');
  });

  test('start_failed_shows_its_detail_after_the_sentence_only_when_one_came', () => {
    const sandbox = 'The sandbox on the server is missing or out of date. Run the installer again at the desk.';
    // Nonces of their own: the loop above dismissed its lines, and a
    // dismissal lasts for the page's lifetime.
    let s = opened('n-sandbox');
    s = appRefused(s, {
      kind: 'app-refused', modelId: 'm1', path: 'Programs/yearly', nonce: 'n-sandbox',
      reason: 'start-failed', detail: sandbox,
    }).state;
    const root = mount();
    renderAppFrame(root, s.app!, noClose, HERE);
    expect(root.querySelector('[data-app-status]')?.textContent)
      .toBe(`The app's command could not be started. ${sandbox}`);
    // Without a detail it reads exactly as it always has.
    const bare = mount();
    renderAppFrame(bare, view({ openNonce: 'n-bare', origin: undefined, refused: { reason: 'start-failed' } }), noClose, HERE);
    expect(bare.querySelector('[data-app-status]')?.textContent)
      .toBe("The app's command could not be started.");
  });

  test('superseded_draws_nothing', () => {
    const s = opened('n1');
    const t = appRefused(s, {
      kind: 'app-refused', modelId: 'm1', path: 'Programs/yearly', nonce: 'n1', reason: 'superseded',
    });
    expect(t.state).toBe(s);
    const root = mount();
    renderAppFrame(root, view({ origin: undefined, refused: { reason: 'superseded' } }), noClose, HERE);
    expect(root.querySelector('[data-app-status]')).toBeNull();
    expect(root.querySelector('iframe')).toBeNull();
  });

  test('the pending line names the app while the open is out', () => {
    const root = mount();
    renderAppFrame(root, opened().app!, noClose, HERE);
    const line = root.querySelector('[data-app-status]') as HTMLElement;
    expect(line.getAttribute('data-app-state')).toBe('pending');
    expect(line.textContent).toBe('Starting yearly…');
    expect(line.classList.contains('is-pending')).toBe(true);
    expect(line.querySelector('[data-dismiss]')).toBeNull();
    expect((root.querySelector('[data-app-back]') as HTMLElement).textContent).toBe('‹ Back');
    expect((root.querySelector('[data-app-title]') as HTMLElement).textContent).toBe('yearly');
  });

  test('silence says what happened and what to do', () => {
    const s = appUnanswered(opened('n1'), {
      kind: 'app-unanswered', modelId: 'm1', path: 'Programs/yearly', nonce: 'n1',
    }).state;
    const root = mount();
    renderAppFrame(root, s.app!, noClose, HERE);
    const line = root.querySelector('[data-app-status]') as HTMLElement;
    expect(line.textContent).toBe('The app did not answer. Try again.');
    expect(line.querySelector('[data-dismiss]')).not.toBeNull();
  });
});

// ---------------------------------------------------------------------------
// The connection and the model: which answer belongs to which open.

describe('answers', () => {
  afterEach(() => { vi.useRealTimers(); });

  test('an open is signed, names its screen, and is answered by nonce', async () => {
    const { conn, events, frames, deliver } = await realConn();
    const nonce = conn.sendOpenApp('m1', 'Programs/yearly', SCREEN);
    const f = frames()[0]!;
    expect(f.type).toBe('open_app');
    const body = f.body as { payload: string; sig: string };
    expect(Object.keys(body).sort()).toEqual(['payload', 'sig']);
    expect(JSON.parse(body.payload)).toEqual({
      action: 'open_app', model_id: 'm1', path: 'Programs/yearly', screen: SCREEN, nonce,
      issued_at: expect.any(Number),
    });
    deliver({
      type: 'app_ready',
      body: { model_id: 'm1', path: 'Programs/yearly', name: 'yearly', origin: ORIGIN, started: true, nonce },
    });
    expect(events).toContainEqual({
      kind: 'app-ready', modelId: 'm1', path: 'Programs/yearly', nonce, name: 'yearly',
      origin: ORIGIN, started: true,
    });
    expect(events.some((e) => e.kind === 'frame')).toBe(false);
    conn.dispose();
  });

  test('a_boundary_refusal_ends_the_wait_with_its_sentence', async () => {
    vi.useFakeTimers();
    // On `control`, where a refusal naming no session the registry holds lands.
    const a = await realConn();
    const n1 = a.conn.sendOpenApp('m1', 'Programs/yearly', SCREEN);
    a.deliver({ type: 'refused', seq: 9, body: { command: 'open_app', because: 'stale' } });
    expect(a.events).toContainEqual({
      kind: 'app-refused-boundary', modelId: 'm1', path: 'Programs/yearly', nonce: n1, reason: 'stale',
    });
    vi.advanceTimersByTime(60_000);
    expect(a.events.some((e) => e.kind === 'app-unanswered')).toBe(false);
    a.conn.dispose();

    // In the session's trace, where a refusal naming a real session lands.
    const b = await realConn();
    const n2 = b.conn.sendOpenApp('m1', 'Programs/yearly', SCREEN);
    b.deliver({
      channel: 'trace/m1', seq: 3, type: 'tunel',
      body: { type: 'tunel', subtype: 'refused', command: 'preview', because: 'stale', state_since: 1 },
    });
    expect(b.events.some((e) => e.kind === 'app-refused-boundary')).toBe(false);
    b.deliver({
      channel: 'trace/m1', seq: 4, type: 'tunel',
      body: { type: 'tunel', subtype: 'refused', command: 'open_app', because: 'replayed', state_since: 1 },
    });
    expect(b.events).toContainEqual({
      kind: 'app-refused-boundary', modelId: 'm1', path: 'Programs/yearly', nonce: n2, reason: 'replayed',
    });
    b.conn.dispose();

    // On screen, in the landing's own words for the reason.
    const s = appBoundaryRefused(opened('n1'), {
      kind: 'app-refused-boundary', modelId: 'm1', path: 'Programs/yearly', nonce: 'n1', reason: 'stale',
    }).state;
    const root = mount();
    renderAppFrame(root, s.app!, noClose, HERE);
    const line = root.querySelector('[data-app-status]') as HTMLElement;
    expect(line.getAttribute('data-app-state')).toBe('boundary');
    expect(line.textContent).toBe('Open app was refused because it was signed too long ago — send it again.');
    expect(line.querySelector('[data-dismiss]')).not.toBeNull();
  });

  test('an_answer_for_an_older_open_is_ignored', async () => {
    // The model: an answer naming anything but the newest send changes nothing.
    const s = appOpenSent(reopenApp(opened('n1')).state, SCREEN, 'n2');
    expect(ready(s, 'n1', true)).toBe(s);
    expect(appRefused(s, {
      kind: 'app-refused', modelId: 'm1', path: 'Programs/yearly', nonce: 'n1', reason: 'exited',
    }).state).toBe(s);
    expect(appUnanswered(s, {
      kind: 'app-unanswered', modelId: 'm1', path: 'Programs/yearly', nonce: 'n1',
    }).state).toBe(s);
    expect(ready(s, 'n2', true).app?.origin).toBe(ORIGIN);

    // The connection: a superseded open's answer is swallowed.
    const { conn, events, deliver } = await realConn();
    const old = conn.sendOpenApp('m1', 'Programs/yearly', SCREEN);
    const now = conn.sendOpenApp('m1', 'Programs/yearly', SCREEN);
    deliver({
      type: 'app_ready',
      body: { model_id: 'm1', path: 'Programs/yearly', name: 'yearly', origin: ORIGIN, started: true, nonce: old },
    });
    expect(events.some((e) => e.kind === 'app-ready')).toBe(false);
    deliver({
      type: 'app_refused',
      body: { model_id: 'm1', path: 'Programs/yearly', reason: 'bad-manifest', detail: 'name', nonce: now },
    });
    expect(events).toContainEqual({
      kind: 'app-refused', modelId: 'm1', path: 'Programs/yearly', nonce: now,
      reason: 'bad-manifest', detail: 'name',
    });
    conn.dispose();
  });

  test('an open nobody answers is reported once, at its deadline', async () => {
    vi.useFakeTimers();
    const { conn, events } = await realConn({ appOpenTimeoutMs: 1000 });
    const nonce = conn.sendOpenApp('m1', 'Programs/yearly', SCREEN);
    vi.advanceTimersByTime(999);
    expect(events.some((e) => e.kind === 'app-unanswered')).toBe(false);
    vi.advanceTimersByTime(1);
    expect(events.filter((e) => e.kind === 'app-unanswered')).toEqual([
      { kind: 'app-unanswered', modelId: 'm1', path: 'Programs/yearly', nonce },
    ]);
    conn.dispose();
  });

  test('back_sends_close_app_with_the_screen_and_returns_where_it_came_from', async () => {
    // The model: Back names the screen, and the explorer is still underneath.
    const s = opened('n1');
    const t = closeApp(s);
    expect(t.effects).toEqual([{ kind: 'send-close-app', modelId: 'm1', path: 'Programs/yearly', screen: SCREEN }]);
    expect(t.state.app).toBeUndefined();
    expect(t.state.files?.modelId).toBe('m1');
    expect(s.app?.returnTo).toBe('files');

    // The wire: unsigned, the three names and nothing else.
    const { conn, frames } = await realConn();
    conn.sendCloseApp('m1', 'Programs/yearly', SCREEN);
    const f = frames()[0]!;
    expect(f.type).toBe('close_app');
    expect(f.body).toEqual({ model_id: 'm1', path: 'Programs/yearly', screen: SCREEN });
    conn.dispose();
  });

  test('back_after_an_automatic_reopen_still_closes_the_screen_and_the_reopen_answer_is_accepted', () => {
    let s = ready(opened('n1'), 'n1', true);
    const reopened = reopenApp(s);
    expect(reopened.effects).toEqual([
      { kind: 'send-open-app', modelId: 'm1', path: 'Programs/yearly', screen: SCREEN },
    ]);
    s = appOpenSent(reopened.state, SCREEN, 'n2');
    expect(s.app?.screen).toBe(SCREEN);
    s = ready(s, 'n2', true);
    expect(s.app?.generation).toBe(2);
    expect(closeApp(s).effects).toEqual([
      { kind: 'send-close-app', modelId: 'm1', path: 'Programs/yearly', screen: SCREEN },
    ]);
  });
});

// ---------------------------------------------------------------------------
// The way in, from the explorer: tapping the row is the whole of it.

describe('tapping opens the app', () => {
  const entry = (name: string, kind = 'file', size = 100) => ({ name, kind, size, modified: 0 });
  const handlers = () => ({
    onListDir: vi.fn(), onReadFile: vi.fn(), onJumpTo: vi.fn(), onReadWindow: vi.fn(),
    onReaderIdle: vi.fn(), onOpenPath: vi.fn(), onCloseFiles: vi.fn(), onPreview: vi.fn(),
    onOpenApp: vi.fn(),
  }) satisfies FilesHandlers;
  const filesView = (entries: FilesView['entries']): FilesView => ({
    modelId: 'm1', path: 'Programs/yearly', entries,
  });
  const tapRow = (root: HTMLElement, name: string): void =>
    (root.querySelector(`[data-entry="${name}"] .rowhit`) as HTMLElement).click();

  // The operator: "simply tapping the file opens the app view."
  test('tapping_an_html_row_opens_the_app', () => {
    const h = handlers();
    const root = mount();
    renderFiles(root, filesView([entry('page.html', 'file', 900), entry('old.HTM', 'file', 10)]), h, 0);
    tapRow(root, 'page.html');
    tapRow(root, 'old.HTM');
    expect(h.onOpenApp.mock.calls).toEqual([
      ['m1', 'Programs/yearly/page.html'],
      ['m1', 'Programs/yearly/old.HTM'],
    ]);
    expect(h.onPreview).not.toHaveBeenCalled();
    expect(h.onReadFile).not.toHaveBeenCalled();
  });

  test('tapping_tunel_app_toml_opens_the_app_with_the_row_path', () => {
    const h = handlers();
    const root = mount();
    renderFiles(root, filesView([entry('app', 'dir'), entry('tunel-app.toml', 'file', 214)]), h, 0);
    tapRow(root, 'tunel-app.toml');
    expect(h.onOpenApp.mock.calls).toEqual([['m1', 'Programs/yearly/tunel-app.toml']]);
    expect(h.onReadFile).not.toHaveBeenCalled();
    // A folder that happens to carry the name is still a folder.
    const g = handlers();
    const other = mount();
    renderFiles(other, filesView([entry('tunel-app.toml', 'dir')]), g, 0);
    tapRow(other, 'tunel-app.toml');
    expect(g.onOpenApp).not.toHaveBeenCalled();
    expect(g.onListDir).toHaveBeenCalledWith('m1', 'Programs/yearly/tunel-app.toml');
  });

  test('no_open_as_app_buttons_remain', () => {
    const root = mount();
    renderFiles(root, filesView([
      entry('app', 'dir'), entry('tunel-app.toml'), entry('page.html'), entry('paper.pdf'),
    ]), handlers(), 0);
    expect(root.querySelector('[data-open-app]')).toBeNull();
    expect(root.querySelector('[data-open-app-row]')).toBeNull();
    expect(root.textContent).not.toContain('Open as app');
    // Every row is one stretched control and nothing else.
    for (const row of root.querySelectorAll('[data-entry]')) {
      expect(row.querySelectorAll('button'), row.getAttribute('data-entry') ?? '').toHaveLength(1);
    }
  });

  test('a_pdf_row_still_hands_off', () => {
    const h = handlers();
    const root = mount();
    renderFiles(root, filesView([entry('paper.pdf', 'file', 1_887_437), entry('notes.md', 'file', 12)]), h, 0);
    tapRow(root, 'paper.pdf');
    expect(h.onPreview).toHaveBeenCalledWith('m1', 'Programs/yearly/paper.pdf', 1_887_437);
    tapRow(root, 'notes.md');
    expect(h.onReadFile).toHaveBeenCalledWith('m1', 'Programs/yearly/notes.md', 0);
    expect(h.onOpenApp).not.toHaveBeenCalled();
  });
});

// ---------------------------------------------------------------------------
// The app itself, through `run()`.

const ROW: ModelRow = {
  id: 'm1', state: 'running', last_activity: 1_700_000_000_000, dir: '/home/op/work',
  harness: 'claude-code',
};

let running: { stop: () => void } | null = null;
afterEach(() => { running?.stop(); running = null; });

const MANIFEST_ROW = 'Programs/yearly/tunel-app.toml';
const PAGE = 'Programs/yearly/page.html';
const LISTING = [
  { name: 'page.html', kind: 'file', size: 900, modified: 1 },
  { name: 'tunel-app.toml', kind: 'file', size: 9, modified: 1 },
];

/** A running app, the explorer open on a folder holding a manifest and a
 *  page, and the app opened by tapping one of their rows (`row`, the manifest
 *  by default). Returns the root and the screen the open named. */
async function openAppFromFiles(row = 'tunel-app.toml'): Promise<{ root: HTMLElement; screen: string }> {
  document.body.innerHTML = '<div id="app"></div>';
  const { run, initialStartup } = await import('../src/app.js');
  await initialStartup;
  const root = mount();
  const keys = generateDeviceKeys();
  const state = { serverPubHex: 'ab'.repeat(32), deviceId: keys.deviceId, wsUrl: 'wss://10.7.0.1/ws' };
  running = await run(state, keys, new TraceCache(512), root);
  mocks.onCb!({ kind: 'status', state: 'live' });
  mocks.onCb!({ kind: 'frame', frame: modelsFrame([ROW]) });
  await vi.waitFor(() => expect(root.querySelector('[data-resident-open="m1"]')).not.toBeNull());
  (root.querySelector('[data-resident-open="m1"]') as HTMLElement).click();
  (root.querySelector('[data-open-files="m1"]') as HTMLElement).click();
  await vi.waitFor(() => expect(root.querySelector('[data-files-shell]')).not.toBeNull());
  mocks.onCb!({ kind: 'file-listing', modelId: 'm1', path: 'Programs/yearly', entries: LISTING });
  (root.querySelector(`[data-entry="${row}"] .rowhit`) as HTMLElement).click();
  expect(root.querySelector('[data-app-shell]')).not.toBeNull();
  expect(mocks.opens).toHaveLength(1);
  // The explorer's own reads are behind it; what is recorded from here on is
  // the app screen's.
  mocks.reads = [];
  return { root, screen: mocks.opens[0]!.screen };
}

function answer(nonce: string, started: boolean): void {
  mocks.onCb!({
    kind: 'app-ready', modelId: 'm1', path: 'Programs/yearly', nonce,
    name: 'yearly', origin: ORIGIN, started,
  });
}

describe('the app screen in the app', () => {
  test('opening from the explorer frames the answer, and Back closes that screen', async () => {
    const { root, screen } = await openAppFromFiles();
    expect(mocks.opens[0]).toMatchObject({ modelId: 'm1', path: MANIFEST_ROW });
    answer('o1', true);
    expect(root.querySelector('iframe[data-app-frame]')?.getAttribute('src')).toBe(`${ORIGIN}/`);
    (root.querySelector('[data-app-back]') as HTMLElement).click();
    expect(mocks.closes).toEqual([{ modelId: 'm1', path: MANIFEST_ROW, screen }]);
    expect(root.querySelector('[data-app-shell]')).toBeNull();
    expect(root.querySelector('[data-files-shell]')).not.toBeNull();
  });

  test('a_new_open_from_files_gets_a_new_screen', async () => {
    const { root, screen } = await openAppFromFiles();
    expect(screen).toMatch(/^[0-9a-f]{32}$/);
    (root.querySelector('[data-app-back]') as HTMLElement).click();
    (root.querySelector('[data-entry="tunel-app.toml"] .rowhit') as HTMLElement).click();
    expect(mocks.opens).toHaveLength(2);
    expect(mocks.opens[1]!.screen).toMatch(/^[0-9a-f]{32}$/);
    expect(mocks.opens[1]!.screen).not.toBe(screen);
  });

  test('returning_to_the_page_reopens_the_app', async () => {
    const { root, screen } = await openAppFromFiles();
    answer('o1', true);
    const frame = root.querySelector('iframe[data-app-frame]') as HTMLIFrameElement;
    document.dispatchEvent(new Event('visibilitychange'));
    expect(mocks.opens).toHaveLength(2);
    expect(mocks.opens[1]).toMatchObject({ modelId: 'm1', path: MANIFEST_ROW, screen });
    // The frame stays while the reopen is out, and the answer to the reopen —
    // not the first open's — is the one that counts.
    expect(root.querySelector('iframe[data-app-frame]')).toBe(frame);
    answer('o1', true);
    expect(frame.getAttribute('data-app-generation')).toBe('1');
    answer('o2', true);
    expect(root.querySelector('iframe[data-app-frame]')).toBe(frame);
    expect(frame.getAttribute('data-app-generation')).toBe('2');
    // Back after the automatic reopen still closes this screen.
    (root.querySelector('[data-app-back]') as HTMLElement).click();
    expect(mocks.closes).toEqual([{ modelId: 'm1', path: MANIFEST_ROW, screen }]);
  });

  test('reconnecting_reopens_the_app', async () => {
    const { root, screen } = await openAppFromFiles();
    answer('o1', true);
    mocks.onCb!({ kind: 'status', state: 'reconnecting' });
    expect(mocks.opens).toHaveLength(1);
    mocks.onCb!({ kind: 'status', state: 'live' });
    expect(mocks.opens).toHaveLength(2);
    expect(mocks.opens[1]).toMatchObject({ modelId: 'm1', path: MANIFEST_ROW, screen });
    // The reconnect's own answer is the one accepted: the frame reloads.
    answer('o2', true);
    expect(root.querySelector('iframe[data-app-frame]')?.getAttribute('data-app-generation')).toBe('2');
    // Live again without a loss in between is not a reconnect.
    mocks.onCb!({ kind: 'status', state: 'live' });
    expect(mocks.opens).toHaveLength(2);
  });

  // A phone pocketed long enough for the socket to drop comes back to the page
  // before the link does. The return must not send into a dead link; the
  // reconnect is what reopens, once.
  test('returning_to_the_page_while_the_link_is_down_waits_for_the_link', async () => {
    const { root, screen } = await openAppFromFiles();
    answer('o1', true);
    mocks.onCb!({ kind: 'status', state: 'reconnecting' });
    const errors: unknown[] = [];
    const onError = (ev: ErrorEvent): void => { errors.push(ev.error); ev.preventDefault(); };
    window.addEventListener('error', onError);
    try {
      expect(() => document.dispatchEvent(new Event('visibilitychange'))).not.toThrow();
    } finally {
      window.removeEventListener('error', onError);
    }
    expect(errors).toEqual([]);
    expect(mocks.opens).toHaveLength(1);
    mocks.onCb!({ kind: 'status', state: 'live' });
    expect(mocks.opens).toHaveLength(2);
    expect(mocks.opens[1]).toMatchObject({ screen });
    answer('o2', false);
    expect(root.querySelector('iframe[data-app-frame]')).not.toBeNull();
  });

  test('an open asked for with no link does not throw, and its deadline still speaks', async () => {
    vi.useFakeTimers();
    try {
      const { conn, events, frames } = await realConn({ appOpenTimeoutMs: 1000 });
      (conn as unknown as { transport: unknown; session: unknown }).transport = null;
      (conn as unknown as { transport: unknown; session: unknown }).session = null;
      let nonce = '';
      expect(() => { nonce = conn.sendOpenApp('m1', 'Programs/yearly', SCREEN); }).not.toThrow();
      expect(nonce).toMatch(/^[0-9a-f]{16}$/);
      expect(frames()).toHaveLength(0);
      vi.advanceTimersByTime(1000);
      expect(events).toContainEqual({ kind: 'app-unanswered', modelId: 'm1', path: 'Programs/yearly', nonce });
      conn.dispose();
    } finally {
      vi.useRealTimers();
    }
  });
});

// ---------------------------------------------------------------------------
// The App switch: the page's own text, read in the one reader, with the app
// kept.
//
// The operator: "I think a toggle is better than a button. And I think the
// better experience is to open the app first with the toggle on. And then if
// you turn it off, then it shows the source. And of course, only for those
// files that can actually be app." What only a phone can show — an answer
// typed into the app still there after the switch goes off and on — rests on
// the frame node and its `src` surviving, which is what these assert; the
// WebKit story types into a real page.

const sourcePane = (root: HTMLElement): HTMLElement | null =>
  root.querySelector('[data-app-source-pane]');
const appShellOf = (root: HTMLElement): HTMLElement =>
  root.querySelector('[data-app-shell]') as HTMLElement;
const tap = (root: HTMLElement, sel: string): void =>
  (root.querySelector(sel) as HTMLElement).click();
/** The one App switch on screen. Exactly one, so a selector never picks a
 *  hidden twin. */
function appSwitch(root: HTMLElement): HTMLInputElement {
  const all = root.querySelectorAll('[data-app-switch]');
  expect(all).toHaveLength(1);
  return all[0] as HTMLInputElement;
}
/** Nothing between `node` and the document is `hidden`. */
function shown(node: Element | null): boolean {
  for (let n = node as HTMLElement | null; n; n = n.parentElement) if (n.hidden) return false;
  return node !== null;
}
/** Turns the switch off (the source) or on (the app), from the other state,
 *  as a finger does: a click on the checkbox. */
function appOff(root: HTMLElement): void {
  const s = appSwitch(root);
  expect(s.checked).toBe(true);
  s.click();
}
function appOn(root: HTMLElement): void {
  const s = appSwitch(root);
  expect(s.checked).toBe(false);
  s.click();
}

function pageWindow(offset: number, text: string, total: number): void {
  mocks.onCb!({ kind: 'file-window', modelId: 'm1', path: PAGE, total, offset, length: text.length, text });
}

function giveGeometry(node: HTMLElement, m: Record<string, number>): void {
  for (const [k, v] of Object.entries(m)) Object.defineProperty(node, k, { value: v, configurable: true });
}

describe('the App switch', () => {
  test('the_switch_is_on_at_opening_labelled_app_at_the_right_of_the_bar', async () => {
    const { root } = await openAppFromFiles('page.html');
    answer('o1', true);
    const sw = appSwitch(root);
    // A real checkbox with the switch role, on: the app is what is shown.
    expect(sw.tagName).toBe('INPUT');
    expect(sw.type).toBe('checkbox');
    expect(sw.getAttribute('role')).toBe('switch');
    expect(sw.checked).toBe(true);
    expect(shown(sw)).toBe(true);
    const label = sw.closest('label') as HTMLLabelElement;
    expect(label.textContent).toBe('App');
    // The Scripts switch's own drawing: the track and its knob beside the word.
    expect(label.querySelector('.scripts-track .scripts-knob')).not.toBeNull();
    const bar = sw.closest('.filesnav') as HTMLElement;
    expect(bar.firstElementChild?.hasAttribute('data-app-back')).toBe(true);
    expect(bar.lastElementChild?.contains(sw)).toBe(true);
    // No Source button, and no second Back.
    expect(root.querySelector('[data-app-source]')).toBeNull();
    expect(root.querySelector('[data-app-source-back]')).toBeNull();
    expect(bar.querySelector('.btn')).toBeNull();
    expect(root.textContent).not.toContain('Source');
    expect(root.querySelectorAll('[data-app-back]')).toHaveLength(1);
  });

  test('turning_it_off_shows_the_source_on_the_same_frame_and_on_returns_to_the_app', async () => {
    const w = watchFrames();
    try {
      const { root } = await openAppFromFiles('page.html');
      expect(mocks.opens[0]).toMatchObject({ modelId: 'm1', path: PAGE });
      answer('o1', true);
      const frame = root.querySelector('iframe[data-app-frame]') as HTMLIFrameElement;
      const src = frame.getAttribute('src');
      expect(w.srcSets()).toBe(1);

      appOff(root);
      expect(mocks.reads).toEqual([{ modelId: 'm1', path: PAGE, offset: 0 }]);
      pageWindow(0, '<h1>Exercise</h1>\n<input id="answer">\n', 40);
      const pane = sourcePane(root)!;
      expect(pane.querySelector(`[data-reader="${PAGE}"]`)?.textContent).toContain('<input id="answer">');
      // Off now, and still the one switch, on screen above the reader.
      expect(appSwitch(root).checked).toBe(false);
      expect(shown(appSwitch(root))).toBe(true);
      expect(shown(root.querySelector('[data-app-back]'))).toBe(true);
      expect(root.querySelector('[data-app-source-back]')).toBeNull();
      // The app is hidden, never removed.
      expect(appShellOf(root).hidden).toBe(true);
      expect(root.querySelector('iframe[data-app-frame]')).toBe(frame);
      expect(frame.isConnected).toBe(true);
      // A redraw leaves the reader where it is.
      mocks.onCb!({ kind: 'frame', frame: modelsFrame([{ ...ROW, last_activity: ROW.last_activity + 1 }]) });
      expect(sourcePane(root)).toBe(pane);
      expect(appSwitch(root).checked).toBe(false);

      appOn(root);
      expect(sourcePane(root)).toBeNull();
      expect(appShellOf(root).hidden).toBe(false);
      expect(appSwitch(root).checked).toBe(true);
      expect(shown(appSwitch(root))).toBe(true);
      expect(root.querySelector('iframe[data-app-frame]')).toBe(frame);
      expect(frame.getAttribute('src')).toBe(src);
      expect(w.srcSets()).toBe(1);
      expect((root.querySelector('[data-app-title]') as HTMLElement).textContent).toBe('yearly');
      expect(root.querySelector('[data-reader]')).toBeNull();
      expect(root.querySelector('[data-files-shell]')).toBeNull();
      // The app is still running: nothing was closed.
      expect(mocks.closes).toEqual([]);
      // And off asks afresh the next time.
      appOff(root);
      expect(mocks.reads).toHaveLength(2);
    } finally {
      w.restore();
    }
  });

  test('back_leaves_the_app_with_the_switch_on', async () => {
    const { root, screen } = await openAppFromFiles('page.html');
    answer('o1', true);
    appOff(root);
    pageWindow(0, '<p>hello</p>\n', 13);
    appOn(root);
    tap(root, '[data-app-back]');
    expect(mocks.closes).toEqual([{ modelId: 'm1', path: PAGE, screen }]);
    expect(root.querySelector('[data-app-shell]')).toBeNull();
    expect(sourcePane(root)).toBeNull();
    const files = root.querySelector('[data-files-shell]') as HTMLElement;
    expect(files.getAttribute('data-files-mode')).toBe('listing');
    expect([...root.querySelectorAll('[data-entry]')].map((r) => r.getAttribute('data-entry')))
      .toEqual(['page.html', 'tunel-app.toml']);
  });

  // ‹ Back is the way out of the app in either state: with the source shown it
  // does not step back to the app, it leaves.
  test('back_leaves_the_app_with_the_switch_off', async () => {
    const { root, screen } = await openAppFromFiles('page.html');
    answer('o1', true);
    appOff(root);
    pageWindow(0, '<p>hello</p>\n', 13);
    const back = root.querySelector('[data-app-back]') as HTMLElement;
    expect(shown(back)).toBe(true);
    expect(back.textContent).toBe('‹ Back');
    back.click();
    expect(mocks.closes).toEqual([{ modelId: 'm1', path: PAGE, screen }]);
    expect(root.querySelector('[data-app-shell]')).toBeNull();
    expect(sourcePane(root)).toBeNull();
    expect(root.querySelector('[data-app-switch]')).toBeNull();
    const files = root.querySelector('[data-files-shell]') as HTMLElement;
    expect(files.getAttribute('data-files-mode')).toBe('listing');
    expect(root.querySelector('[data-reader]')).toBeNull();
  });

  // The knob is the navigation state's, never the finger's: a native checkbox
  // moves the moment it is tapped, and left there it would draw a state the
  // screen is not in.
  test('the_switch_follows_the_state_not_the_tap', () => {
    const root = mount();
    const app = ready(opened('n1'), 'n1', true).app!;
    const asked: string[] = [];
    const h = {
      ...noClose,
      onOpenAppSource: () => { asked.push('source'); },
      onCloseAppSource: () => { asked.push('app'); },
    };
    renderAppFrame(root, app, h, HERE);
    appSwitch(root).click();
    // Asked, and nothing redrew: still on.
    expect(asked).toEqual(['source']);
    expect(appSwitch(root).checked).toBe(true);
    expect(sourcePane(root)).toBeNull();
    // The state says the source: off, whatever was last tapped.
    renderAppFrame(root, { ...app, source: { loading: true } }, h, HERE);
    expect(appSwitch(root).checked).toBe(false);
    appSwitch(root).click();
    expect(asked).toEqual(['source', 'app']);
    expect(appSwitch(root).checked).toBe(false);
    expect(sourcePane(root)).not.toBeNull();
    // And back to the app when the state says so.
    renderAppFrame(root, app, h, HERE);
    expect(appSwitch(root).checked).toBe(true);
    expect(sourcePane(root)).toBeNull();
    expect(appShellOf(root).hidden).toBe(false);
  });

  test('a_refused_source_and_a_late_answer_leave_the_switch_consistent', async () => {
    const { root } = await openAppFromFiles('page.html');
    answer('o1', true);
    appOff(root);
    mocks.onCb!({
      kind: 'file-window', modelId: 'm1', path: PAGE, total: 5_000_000, offset: 0, length: 0, text: '',
      refused: 'too_large',
    });
    // Refused: the source is still what is shown, so the switch stays off.
    expect(sourcePane(root)).not.toBeNull();
    expect(appSwitch(root).checked).toBe(false);
    appOn(root);
    appOff(root);
    appOn(root);
    // A late answer for the source just put away lands nowhere: still on.
    pageWindow(0, '<p>late</p>\n', 12);
    mocks.onCb!({ kind: 'read-unanswered', modelId: 'm1', path: PAGE });
    expect(sourcePane(root)).toBeNull();
    expect(appShellOf(root).hidden).toBe(false);
    expect(appSwitch(root).checked).toBe(true);
  });

  test('source_loads_further_windows_when_scrolled', async () => {
    const { root } = await openAppFromFiles('page.html');
    answer('o1', true);
    appOff(root);
    const first = `${'<p>first window</p>\n'.repeat(5)}`;
    pageWindow(0, first, 300);
    const sc = sourcePane(root)!.querySelector('[data-reader-scroll]') as HTMLElement;
    giveGeometry(sc, { clientHeight: 600, scrollHeight: 2000, scrollTop: 1500 });
    sc.dispatchEvent(new Event('scroll'));
    expect(mocks.reads.at(-1)).toEqual({ modelId: 'm1', path: PAGE, offset: first.length });
    // Asked for, and said so, at the end it was asked for.
    expect(sc.querySelector('[data-reader-loading]')).not.toBeNull();
    const second = '<p>second window</p>\n';
    pageWindow(first.length, second, 300);
    expect(sc.textContent).toContain('second window');
    expect(sc.textContent).toContain('first window');
    // Still near the bottom, so the reader goes on from where the span now ends.
    expect(mocks.reads.at(-1)).toEqual({ modelId: 'm1', path: PAGE, offset: first.length + second.length });
  });

  test('source_shows_a_refusal_and_a_silence', async () => {
    const { root } = await openAppFromFiles('page.html');
    answer('o1', true);
    appOff(root);
    mocks.onCb!({
      kind: 'file-window', modelId: 'm1', path: PAGE, total: 5_000_000, offset: 0, length: 0, text: '',
      refused: 'too_large',
    });
    expect(sourcePane(root)!.querySelector('[data-reader-refused="too_large"]')?.textContent)
      .toBe('This file is too large for the reader to open.');

    appOn(root);
    appOff(root);
    mocks.onCb!({ kind: 'read-unanswered', modelId: 'm1', path: PAGE });
    const pane = sourcePane(root)!;
    const line = pane.querySelector('[data-app-source-error]') as HTMLElement;
    expect(line.textContent).toContain('Nothing came back from that read. Ask for it again.');
    // Nothing is in flight any more, so nothing says it is loading.
    expect(pane.querySelector('[data-reader-loading]')).toBeNull();
    // Red, so it carries the ×, and the × puts it away through redraws.
    tap(line, '[data-dismiss]');
    mocks.onCb!({ kind: 'frame', frame: modelsFrame([{ ...ROW, last_activity: ROW.last_activity + 2 }]) });
    expect(pane.querySelector('[data-app-source-error]')).toBeNull();
  });

  test('a_late_source_answer_after_closing_is_ignored', async () => {
    const { root } = await openAppFromFiles('page.html');
    answer('o1', true);
    appOff(root);
    appOn(root);
    pageWindow(0, '<p>late</p>\n', 12);
    mocks.onCb!({ kind: 'read-unanswered', modelId: 'm1', path: PAGE });
    expect(sourcePane(root)).toBeNull();
    expect(root.querySelector('[data-reader]')).toBeNull();
    expect(appShellOf(root).hidden).toBe(false);
    // Nor did it land on the listing underneath.
    tap(root, '[data-app-back]');
    expect(root.querySelector('[data-files-shell]')?.getAttribute('data-files-mode')).toBe('listing');
    expect(root.querySelector('[data-files-error]')).toBeNull();

    // The model, directly: the answer hands the same state back.
    const t = openApp(fileListing(openFiles(initialNavigation, 'm1', 'Programs/yearly').state, {
      kind: 'file-listing', modelId: 'm1', path: 'Programs/yearly', entries: LISTING,
    }).state, 'm1', PAGE, SCREEN).state;
    const closed = closeAppSource(openAppSource(t).state).state;
    expect(closed.app?.source).toBeUndefined();
    expect(fileWindow(closed, {
      kind: 'file-window', modelId: 'm1', path: PAGE, total: 12, offset: 0, length: 12, text: '<p>late</p>\n',
    }).state).toBe(closed);
    expect(readUnanswered(closed, { kind: 'read-unanswered', modelId: 'm1', path: PAGE }).state).toBe(closed);
  });

  // The read Source sent can still be out when the app screen it was for is
  // gone: Source, Back, Back. Its answer, its silence or its queued follow-up
  // must not reach the listing the operator is now standing on.
  test('a_late_source_answer_after_closing_the_app_is_ignored', async () => {
    const { root } = await openAppFromFiles('page.html');
    answer('o1', true);
    appOff(root);
    appOn(root);
    tap(root, '[data-app-back]');
    // In the order the connection raises them: the first read's answer, which
    // releases a follow-up queued behind it, then that follow-up's silence.
    pageWindow(0, '<p>late</p>\n', 12);
    mocks.onCb!({ kind: 'read-queue-released', modelId: 'm1', path: PAGE, offset: 12 });
    mocks.onCb!({ kind: 'read-unanswered', modelId: 'm1', path: PAGE });
    const files = root.querySelector('[data-files-shell]') as HTMLElement;
    expect(files.getAttribute('data-files-mode')).toBe('listing');
    expect(root.querySelector('[data-reader]')).toBeNull();
    expect(root.querySelector('[data-files-error]')).toBeNull();
    expect(files.textContent).not.toContain('Loading');

    // The model: nothing lands, and nothing is remembered as where the
    // explorer was.
    const listed = fileListing(openFiles(initialNavigation, 'm1', 'Programs/yearly').state, {
      kind: 'file-listing', modelId: 'm1', path: 'Programs/yearly', entries: LISTING,
    }).state;
    const withApp = appOpenSent(openApp(listed, 'm1', PAGE, SCREEN).state, SCREEN, 'n1');
    const gone = closeApp(closeAppSource(openAppSource(withApp).state).state).state;
    const late = fileWindow(gone, {
      kind: 'file-window', modelId: 'm1', path: PAGE, total: 12, offset: 0, length: 12, text: '<p>late</p>\n',
    });
    expect(late.state.files).toBe(listed.files);
    expect(late.effects).toEqual([]);
    expect(readUnanswered(gone, { kind: 'read-unanswered', modelId: 'm1', path: PAGE }).state.files)
      .toBe(listed.files);
    expect(readReleased(gone, { kind: 'read-queue-released', modelId: 'm1', path: PAGE }).state.files)
      .toBe(listed.files);
  });

  test('an_unreadable_source_answer_after_closing_source_is_ignored', async () => {
    const diagnostic = vi.spyOn(console, 'error').mockImplementation(() => {});
    try {
      const { root } = await openAppFromFiles('page.html');
      answer('o1', true);
      appOff(root);
      appOn(root);
      mocks.onCb!({ kind: 'error', message: 'a file window could not be read: bad', about: 'files' });
      expect(root.querySelector('[data-app-source-error]')).toBeNull();
      tap(root, '[data-app-back]');
      expect(root.querySelector('[data-files-shell]')?.getAttribute('data-files-mode')).toBe('listing');
      expect(root.querySelector('[data-files-error]')).toBeNull();

      const listed = fileListing(openFiles(initialNavigation, 'm1', 'Programs/yearly').state, {
        kind: 'file-listing', modelId: 'm1', path: 'Programs/yearly', entries: LISTING,
      }).state;
      const withApp = appOpenSent(openApp(listed, 'm1', PAGE, SCREEN).state, SCREEN, 'n1');
      const closed = closeAppSource(openAppSource(withApp).state).state;
      expect(filesError(closed).state.files).toBe(listed.files);
      expect(closeApp(filesError(closed).state).state.files?.error).toBeUndefined();
      expect(diagnostic.mock.calls).toEqual([['a file window could not be read: bad']]);
    } finally {
      diagnostic.mockRestore();
    }
  });

  // A new ask from the explorer supersedes the old read on the wire, so the
  // explorer's own answers land again — including for the same page, read as
  // text from a typed path.
  test('an_explorer_ask_after_a_closed_source_takes_its_answers_again', () => {
    const listed = fileListing(openFiles(initialNavigation, 'm1', 'Programs/yearly').state, {
      kind: 'file-listing', modelId: 'm1', path: 'Programs/yearly', entries: LISTING,
    }).state;
    const withApp = appOpenSent(openApp(listed, 'm1', PAGE, SCREEN).state, SCREEN, 'n1');
    const gone = closeApp(closeAppSource(openAppSource(withApp).state).state).state;
    const asked = openPath(gone, 'm1', PAGE).state;
    const landed = fileWindow(asked, {
      kind: 'file-window', modelId: 'm1', path: PAGE, total: 12, offset: 0, length: 12, text: '<p>text</p>\n',
    }).state;
    expect(landed.files?.file?.path).toBe(PAGE);
    // And an unreadable answer to that ask is the explorer's too.
    expect(filesError(openPath(gone, 'm1', PAGE).state).state.files?.error).toBe('That answer could not be read.');
  });

  test('source_never_changes_the_listing_underneath', () => {
    const listed = fileListing(openFiles(initialNavigation, 'm1', 'Programs/yearly').state, {
      kind: 'file-listing', modelId: 'm1', path: 'Programs/yearly', entries: LISTING,
    }).state;
    let s = appOpenSent(openApp(listed, 'm1', PAGE, SCREEN).state, SCREEN, 'n1');
    const listing = s.files;
    expect(listing?.entries).toHaveLength(2);

    const opened = openAppSource(s);
    expect(opened.effects).toEqual([{ kind: 'send-read', modelId: 'm1', path: PAGE, offset: 0 }]);
    s = opened.state;
    expect(s.app?.source).toEqual({ loading: true });
    expect(s.files).toBe(listing);

    const win = (offset: number, ch: string, refused?: string) => (x: NavigationState) => fileWindow(x, {
      kind: 'file-window', modelId: 'm1', path: PAGE, total: 300, offset,
      length: refused ? 0 : 100, text: refused ? '' : ch.repeat(100), ...(refused ? { refused } : {}),
    });
    const steps: [string, (x: NavigationState) => Transition<NavigationState>][] = [
      ['the first window', win(0, 'a')],
      ['a refill asked for', (x) => readWindow(x, { modelId: 'm1', path: PAGE, offset: 100 })],
      ['a queued window released', (x) => readReleased(x, {
        kind: 'read-queue-released', modelId: 'm1', path: PAGE, offset: 100,
      })],
      ['the next window', win(100, 'b')],
      ['the reader at rest', (x) => readerIdle(x, {
        modelId: 'm1', path: PAGE, keepNear: 'top', heights: [{ offset: 0, height: 40 }],
      })],
      ['a jump', (x) => readJump(x, { modelId: 'm1', path: PAGE, offset: 200 })],
      ['the jump answered', win(200, 'c')],
      ['an edge refused', win(300, '', 'unreadable')],
      ['a silence', (x) => readUnanswered(x, { kind: 'read-unanswered', modelId: 'm1', path: PAGE })],
      ['an unreadable answer', (x) => filesError(x)],
    ];
    for (const [what, step] of steps) {
      const before = s.app?.source;
      const t = step(s);
      s = t.state;
      expect(s.files, what).toBe(listing);
      expect(s.app?.source, what).not.toBe(before);
      for (const eff of t.effects) {
        expect(eff.kind, what).not.toBe('save-explorer-location');
      }
    }
    const src = s.app!.source!;
    expect(src.file?.windows.map((w) => w.offset)).toEqual([200]);
    expect(src.error).toBe('That answer could not be read.');
    expect(readWindow(opened.state, { modelId: 'm1', path: PAGE, offset: 100 }).effects).toEqual([
      { kind: 'send-read-window', modelId: 'm1', path: PAGE, offset: 100 },
    ]);
    // Back from Source, then from the app: the listing is the one it was.
    s = closeAppSource(s).state;
    expect(s.app?.source).toBeUndefined();
    expect(closeApp(s).state.files).toBe(listing);
  });
});

// ---------------------------------------------------------------------------
// Path links: a path in a reply. A page or an app manifest opens as the app,
// by the rule a row tap uses (`opensAsApp`), with the switch on; anything else
// opens the explorer on the path, as before.

/** The app, open on resident m1's conversation, with one reply from it that
 *  names `paths` as code spans. Returns the root once every link is drawn. */
async function conversationWithLinks(paths: readonly string[], retry?: 'false' | 'throw' | 'busy' | 'timeout'): Promise<HTMLElement> {
  document.body.innerHTML = '<div id="app"></div>';
  const { run, initialStartup } = await import('../src/app.js');
  await initialStartup;
  const root = mount();
  const keys = generateDeviceKeys();
  const cache = new TraceCache(512);
  const state = { serverPubHex: 'ab'.repeat(32), deviceId: keys.deviceId, wsUrl: 'wss://10.7.0.1/ws' };
  running = await run(state, keys, cache, root);
  mocks.onCb!({ kind: 'status', state: 'live' });
  mocks.onCb!({ kind: 'frame', frame: modelsFrame([ROW]) });
  await vi.waitFor(() => expect(root.querySelector('[data-resident-open="m1"]')).not.toBeNull());
  (root.querySelector('[data-resident-open="m1"]') as HTMLElement).click();
  const reply: Frame = {
    v: 1, channel: 'trace/m1', seq: 1, ts: 1_700_000_000_100, type: 'trace', content_type: 'application/json',
    body: {
      type: 'assistant',
      message: { content: [{ type: 'text', text: paths.map((p) => `see \`${p}\``).join('\n\n') }] },
    },
  };
  cache.append(reply);
  const before = mocks.resolves.length;
  if (retry === 'false' || retry === 'throw') mocks.resolveMode = retry;
  mocks.onCb!({ kind: 'frame', frame: reply });
  if (retry === 'false' || retry === 'throw') {
    // Draw synchronously: polling could span other legitimate later draws
    // while the mock is still refusing sends, obscuring an immediate retry.
    mocks.onCb!({ kind: 'status', state: 'live' });
    expect(mocks.resolves).toHaveLength(before + 1);
  } else await vi.waitFor(() => expect(mocks.resolves.length).toBeGreaterThan(before));
  if (retry) {
    const request = mocks.resolves.at(-1)!;
    const attempts = mocks.resolves.length;
    if (retry === 'busy') mocks.onCb!({ kind: 'resolve-paths', modelId: 'm1', nonce: request.nonce,
      answer: { nonce: request.nonce, busy: true } });
    if (retry === 'timeout') mocks.onCb!({ kind: 'resolve-paths-unanswered', modelId: 'm1', nonce: request.nonce });
    expect(root.querySelector('[data-path-link]')).toBeNull();
    expect(mocks.resolves).toHaveLength(attempts);
    mocks.resolveMode = 'sent';
    mocks.onCb!({ kind: 'status', state: 'live' });
    await vi.waitFor(() => expect(mocks.resolves.length).toBe(attempts + 1));
  }
  if (paths.length > 32) {
    // Drain queued batches even after the operator has left the conversation.
    tap(root, '[data-open-files]');
    await vi.waitFor(() => expect(root.querySelector('[data-files-shell]')).not.toBeNull());
  }
  let index = mocks.resolves.length - 1;
  let resolved = 0;
  while (resolved < paths.length) {
    await vi.waitFor(() => expect(mocks.resolves[index]).toBeDefined());
    const request = mocks.resolves[index++]!;
    mocks.onCb!({ kind: 'resolve-paths', modelId: 'm1', nonce: request.nonce,
      answer: { nonce: request.nonce, results: request.candidates.map((path) => ({ path })) } });
    resolved += request.candidates.length;
  }
  if (paths.length > 32) tap(root, '[data-files-back="chat"]');
  for (const p of paths) {
    await vi.waitFor(() => expect(root.querySelector(`[data-path-link="${p}"]`)).not.toBeNull());
  }
  return root;
}

describe('path links', () => {
  test.each(['false', 'throw', 'busy', 'timeout'] as const)('a %s resolution retries only on a later draw', async (retry) => {
    const root = await conversationWithLinks(['README'], retry);
    expect(root.querySelector('[data-path-link="README"]')?.textContent).toBe('README');
  });

  test('successful_path_answers_drain_bounded_batches', async () => {
    const root = await conversationWithLinks(Array.from({ length: 40 }, (_, i) => `file-${i}.md`));
    expect(root.querySelectorAll('[data-path-link]')).toHaveLength(40);
    expect(mocks.resolves.map((r) => r.candidates.length)).toEqual([32, 8]);
  });

  test.each(['static-app/page.html', 'apps/yearly/tunel-app.toml'])(
    'a link to %s opens it as an app, with the switch on', async (p) => {
      const root = await conversationWithLinks([p]);
      tap(root, `[data-path-link="${p}"]`);
      expect(mocks.opens).toHaveLength(1);
      expect(mocks.opens[0]).toMatchObject({ modelId: 'm1', path: p });
      expect(mocks.opens[0]!.screen).toMatch(/^[0-9a-f]{32}$/);
      expect(root.querySelector('[data-app-shell]')).not.toBeNull();
      expect(root.querySelector('[data-files-shell]')).toBeNull();
      // No read was asked for: the explorer was never opened on it.
      expect(mocks.reads).toEqual([]);
      expect(appSwitch(root).checked).toBe(true);
      // Back from an app opened from the conversation is the conversation, and
      // the app is stopped.
      answer('o1', true);
      tap(root, '[data-app-back]');
      expect(mocks.closes).toEqual([{ modelId: 'm1', path: p, screen: mocks.opens[0]!.screen }]);
      expect(root.querySelector('[data-app-shell]')).toBeNull();
      expect(root.querySelector('[data-files-shell]')).toBeNull();
      expect(root.querySelector(`[data-path-link="${p}"]`)).not.toBeNull();
    });

  test.each([
    ['notes.md', 'notes.md'],
    ['a file without an extension', 'static-app/assets'],
    ['a name that only contains the manifest name', 'apps/not-tunel-app.toml'],
  ])('a link to %s still opens the explorer on it', async (_what, p) => {
    const root = await conversationWithLinks([p]);
    tap(root, `[data-path-link="${p}"]`);
    expect(mocks.opens).toEqual([]);
    expect(root.querySelector('[data-app-shell]')).toBeNull();
    expect(root.querySelector('[data-files-shell]')).not.toBeNull();
    expect(mocks.reads).toEqual([{ modelId: 'm1', path: p }]);
  });
});

// ---------------------------------------------------------------------------
// Constants held against the Rust that defines them.

// The repository root. A path, not a URL off `import.meta.url`: this file
// runs with the page's address set to tunel's, and that URL is not a file.
const REPO = path.resolve(__dirname, '../..');

function rustSource(file: string): string {
  return readFileSync(path.join(REPO, file), 'utf8');
}

function rustSecs(file: string, name: string): number {
  const m = new RegExp(`pub const ${name}: Duration = Duration::from_(secs|millis)\\((\\d+)\\)`).exec(rustSource(file));
  if (!m) throw new Error(`${name} not found in ${file}`);
  return m[1] === 'secs' ? Number(m[2]) * 1000 : Number(m[2]);
}

function rustCount(file: string, name: string): number {
  const m = new RegExp(`pub const ${name}: usize = (\\d+);`).exec(rustSource(file));
  if (!m) throw new Error(`${name} not found in ${file}`);
  return Number(m[1]);
}

describe('constants', () => {
  test('the_open_deadline_exceeds_the_worst_case_open', async () => {
    const { appOpenTimeoutMs } = await vi.importActual<typeof import('../src/conn.js')>('../src/conn.js');
    const LAUNCH = 'crates/tunel-cp/src/app/launch.rs';
    const PROBE = 'crates/tunel-cp/src/app/probe.rs';
    const grace = rustSecs(LAUNCH, 'APP_STOP_GRACE');
    const stopMargin = rustSecs(LAUNCH, 'STOP_MARGIN');
    const query = rustSecs(LAUNCH, 'QUERY_DEADLINE');
    const start = rustSecs(LAUNCH, 'START_DEADLINE');
    const interfaceCheck = rustSecs(LAUNCH, 'INTERFACE_DEADLINE');
    const privateTmpCheck = rustSecs('crates/tunel-cp/src/sandbox_policy.rs', 'PRIVATE_TMP_QUERY_DEADLINE');
    const ready = rustSecs('crates/tunel-cp/src/app/supervisor.rs', 'APP_READY_DEADLINE');
    const probe = rustSecs(PROBE, 'APP_PROBE_TIMEOUT');
    const poll = rustSecs(PROBE, 'READY_POLL');
    const redirects = rustCount(PROBE, 'MAX_REDIRECTS');

    // One systemd stop: `systemctl stop` bounded by the grace plus its
    // margin, then a state query when that stop reports failure.
    const stop = grace + stopMargin + query;
    // Everything one open can run, in order, before it answers.
    const worst =
      stop                        // an earlier Back's stop holding the open lock
      + query                     // is the running app still running (reuse)
      + stop                      // the previous app stopped
      + query                     // is anything left on this app's unit
      + stop                      // a unit left there stopped
      + interfaceCheck + privateTmpCheck // sequential launch prerequisites
      + start                     // systemd-run reports the unit started
      + ready + poll + probe + query // the ready loop, and its last pass's overshoot
      + probe                     // every address beyond loopback, at once
      + (redirects + 1) * probe   // the entry and each redirect it follows
      + stop;                     // a failed check stops the app before answering
    expect(appOpenTimeoutMs).toBeGreaterThan(worst);
    expect(appOpenTimeoutMs).toBe(150000);
  });

  test('the app port range matches proto', () => {
    const src = readFileSync(path.join(REPO, 'crates/proto/src/app.rs'), 'utf8');
    const m = /pub const APP_PORTS: RangeInclusive<u16> = (\d+)\.\.=(\d+);/.exec(src);
    expect(m).not.toBeNull();
    expect([APP_PORT_LO, APP_PORT_HI]).toEqual([Number(m![1]), Number(m![2])]);
  });
});
