// @vitest-environment jsdom
// @vitest-environment-options {"url":"https://10.7.0.1:8443/"}
// Test each layer through its owner: connection signing, deadlines, correlation and
// boundary refusals through real `Conn`, answer ownership through the navigation model,
// and frame sandboxing and wording through the views. Test explorer entry, Back and
// reopens through `run()` with only the connection mocked. Set the document URL to the
// tunnel origin so frame-origin checks use the same origin relationship as a phone.
import './helpers/jsdom-ranges.js';
import { test, expect, vi, beforeEach, afterEach, describe } from 'vitest';
import { readFileSync } from 'node:fs';
import path from 'node:path';
import 'fake-indexeddb/auto';
import type { ConnEvent, Transport } from '../src/connection/conn.js';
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
  initialNavigation, openFile, reopenApp, appOpenSent, appReady, appRefused, appBoundaryRefused,
  appUnanswered, fileBack, openFiles, showRendered, editorWindow, fileListing, fileWindow,
  readWindow, readJump, readerIdle, readUnanswered, filesError,
} from '../src/model/navigation.js';
import { EDIT_MAX_BYTES } from '../src/model/editor-limits.js';
import { mountEditor, langFor } from '../src/editor/editor.js';
import { editorIn } from '../src/views/editor-screen.js';
import type { AppScreenState, NavigationState, Transition } from '../src/model/types.js';
import { VIEWPORT_LOCKED, VIEWPORT_ZOOMABLE } from '../src/viewport.js';

const HERE = 'https://10.7.0.1:8443/';
const ORIGIN = 'https://10.7.0.1:8600';
const SCREEN = 'ab'.repeat(16);

// App-level tests use the connection mock. Connection tests use `importActual` to
// exercise the implementation.

const mocks = vi.hoisted(() => ({
  onCb: undefined as ((e: ConnEvent) => void) | undefined,
  opens: [] as { modelId: string; path: string; screen: string; nonce: string }[],
  closes: [] as { modelId: string; path: string; screen: string }[],
  previews: [] as { modelId: string; path: string }[],
  reads: [] as { modelId: string; path: string; offset?: number }[],
  resolves: [] as { modelId: string; candidates: readonly string[]; nonce: string }[],
  writes: [] as { modelId: string; path: string; uploadId: string; part: number; parts: number; baseSha256: string; text: string }[],
  resolveMode: 'sent' as 'sent' | 'false' | 'throw',
  retries: 0,
}));

vi.mock('../src/connection/conn.js', async () => {
  const actual = await vi.importActual<typeof import('../src/connection/conn.js')>('../src/connection/conn.js');
  return {
    ...actual,
    Conn: class {
      on(cb: (e: ConnEvent) => void): void { mocks.onCb = cb; }
      resume(): Promise<void> { return Promise.resolve(); }
      retryNow(): void { mocks.retries += 1; }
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
      writeFits(): boolean { return true; }
      sendWritePart(p: (typeof mocks.writes)[number]): string {
        mocks.writes.push(p);
        return `w${mocks.writes.length}`;
      }
      hasPendingForget(): boolean { return false; }
      historyBounds(): undefined { return undefined; }
      dispose(): void {}
    },
  };
});

async function realConn(opts: { appOpenTimeoutMs?: number } = {}) {
  const { Conn } = await vi.importActual<typeof import('../src/connection/conn.js')>('../src/connection/conn.js');
  const sent: Uint8Array[] = [];
  const t: Transport = {
    send: (x) => { sent.push(x as Uint8Array); },
    onBinary: () => {}, onText: () => {}, onClose: () => {}, close: () => {},
  };
  const conn = new Conn({
    keys: generateDeviceKeys(), cache: new TraceCache(16), connect: () => t, now: () => 1234, ...opts,
  });
  // Use identity encryption so sent frames can be inspected directly.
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


function opened(nonce = 'n1'): NavigationState {
  const files = openFiles(initialNavigation, 'm1', 'Programs/yearly').state;
  const t = openFile(files, 'm1', 'Programs/yearly/tunel-app.toml', { kind: 'listing', folder: 'Programs/yearly' }, { screen: SCREEN });
  return appOpenSent(t.state, SCREEN, nonce);
}

function ready(s: NavigationState, nonce: string, started: boolean): NavigationState {
  return appReady(s, {
    kind: 'app-ready', modelId: 'm1', path: 'Programs/yearly/tunel-app.toml', nonce,
    name: 'yearly', origin: ORIGIN, started,
  }).state;
}

const view = (over: Partial<AppScreenState> = {}): AppScreenState => ({
  modelId: 'm1', path: 'Programs/yearly/tunel-app.toml', screen: SCREEN, openNonce: 'n1',
  generation: 1, from: { kind: 'listing', folder: 'Programs/yearly' }, name: 'yearly', origin: ORIGIN, ...over,
});

/** Observe both property and attribute writes to `src`, including their order relative
 * to sandbox assignment.
 */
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
  onFileBack: () => {},
  onReadWindow: () => {}, onReaderIdle: () => {}, onJumpTo: () => {},
  onEditorSwitch: () => {}, onEditorDirty: () => {}, onEditorPath: () => {},
  onOpenFile: () => {}, onEditorRetry: () => {}, onEditorConflict: () => {},
};

// Mutation: always draw Back regardless of where the app opened.
test('the app’s Back says where the page was opened from', () => {
  const root = mount();
  const onFileBack = vi.fn();
  for (const [from, label] of [[{ kind: 'chat' }, 'Chat'], [{ kind: 'file', path: 'notes/a.md' }, 'File']] as const) {
    renderAppFrame(root, view({ from }), { ...noClose, onFileBack }, HERE);
    const back = root.querySelector('[data-app-back]') as HTMLElement;
    expect(back.textContent).toBe(label);
    back.click();
  }
  expect(onFileBack).toHaveBeenCalledTimes(2);
});

beforeEach(() => {
  mocks.onCb = undefined;
  mocks.opens = [];
  mocks.retries = 0;
  mocks.closes = [];
  mocks.previews = [];
  mocks.reads = [];
  mocks.resolves = [];
  mocks.resolveMode = 'sent';
});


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
        'This app can’t be shown here.');
    }
    expect(isFramableAppOrigin(`https://10.7.0.1:${APP_PORT_LO}`, HERE)).toBe(true);
    expect(isFramableAppOrigin(`https://10.7.0.1:${APP_PORT_HI}`, HERE)).toBe(true);
  });

  // The sandbox grants `allow-same-origin`, so framing tunel's own origin would expose
  // device keys. Put tunel on a port inside the app range to isolate rejection by the
  // own-origin check.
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

      s = appOpenSent(reopenApp(s).state, SCREEN, 'n2');
      renderAppFrame(root, s.app!, noClose, HERE);
      s = ready(s, 'n2', false);
      renderAppFrame(root, s.app!, noClose, HERE);
      expect(w.srcSets()).toBe(1);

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


describe('the words', () => {
  test('each_refusal_reason_shows_its_sentence', () => {
    for (const [reason, sentence] of Object.entries(APP_REFUSAL_SENTENCE)) {
      const detail = reason === 'bad-manifest' ? 'command must not be empty' : undefined;
      let s = opened('n1');
      s = appRefused(s, {
        kind: 'app-refused', modelId: 'm1', path: 'Programs/yearly/tunel-app.toml', nonce: 'n1',
        reason: reason as AppRefusal, ...(detail !== undefined ? { detail } : {}),
      }).state;
      const root = mount();
      renderAppFrame(root, s.app!, noClose, HERE);
      const line = root.querySelector('[data-app-status]') as HTMLElement;
      expect(line, reason).not.toBeNull();
      expect(line.getAttribute('data-app-state')).toBe('refused');
      expect(line.querySelector('.unfold-msg')?.textContent ?? line.textContent).toBe(sentence);
      expect(root.querySelector('iframe')).toBeNull();
      // Refusals require a 44px dismissal control whose dismissal persists across
      // renders.
      const dismiss = line.querySelector('[data-dismiss]') as HTMLElement;
      expect(dismiss, reason).not.toBeNull();
      dismiss.click();
      renderAppFrame(root, s.app!, noClose, HERE);
      expect(root.querySelector('[data-app-status]'), reason).toBeNull();
    }
    expect(APP_REFUSAL_SENTENCE['bad-manifest']).toBe('The app’s settings file has a mistake.');
  });

  test('start_failed_shows_its_detail_after_the_sentence_only_when_one_came', () => {
    const sandbox = 'The sandbox on the server is missing or out of date. Run the installer again at the desk.';
    // Use distinct nonces because prior refusal dismissals persist for the page
    // lifetime.
    let s = opened('n-sandbox');
    s = appRefused(s, {
      kind: 'app-refused', modelId: 'm1', path: 'Programs/yearly/tunel-app.toml', nonce: 'n-sandbox',
      reason: 'start-failed', detail: sandbox,
    }).state;
    const root = mount();
    renderAppFrame(root, s.app!, noClose, HERE);
    expect(root.querySelector('[data-app-status]')?.textContent)
      .toBe('The app’s command could not be started. The sandbox is missing or out of date. Run the installer again on the computer.');
    const bare = mount();
    renderAppFrame(bare, view({ openNonce: 'n-bare', origin: undefined, refused: { reason: 'start-failed' } }), noClose, HERE);
    expect(bare.querySelector('[data-app-status]')?.textContent)
      .toBe('The app’s command could not be started.');
  });

  test('superseded_draws_nothing', () => {
    const s = opened('n1');
    const t = appRefused(s, {
      kind: 'app-refused', modelId: 'm1', path: 'Programs/yearly/tunel-app.toml', nonce: 'n1', reason: 'superseded',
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
    expect((root.querySelector('[data-app-back]') as HTMLElement).textContent).toBe('Files');
    expect((root.querySelector('[data-app-title]') as HTMLElement).textContent).toBe('yearly');
  });

  test('silence says what happened and what to do', () => {
    const s = appUnanswered(opened('n1'), {
      kind: 'app-unanswered', modelId: 'm1', path: 'Programs/yearly/tunel-app.toml', nonce: 'n1',
    }).state;
    const root = mount();
    renderAppFrame(root, s.app!, noClose, HERE);
    const line = root.querySelector('[data-app-status]') as HTMLElement;
    expect(line.textContent).toBe('No answer. Try again.');
    expect(line.querySelector('[data-dismiss]')).not.toBeNull();
  });
});

// Verify which app-open answer belongs to the current request at both connection and
// model boundaries.

describe('answers', () => {
  afterEach(() => { vi.useRealTimers(); });

  test('an app_ready manifest reaches the app-ready event, and its absence stays absent', async () => {
    const { conn, events, deliver } = await realConn();
    for (const manifest of [false, undefined]) {
      const nonce = conn.sendOpenApp('m1', 'Programs/yearly/tunel-app.toml', SCREEN);
      deliver({ type: 'app_ready', body: { model_id: 'm1', path: 'Programs/yearly/tunel-app.toml', name: 'yearly', origin: ORIGIN, started: true, nonce, ...(manifest !== undefined ? { manifest } : {}) } });
      expect(events.at(-1)).toStrictEqual({ kind: 'app-ready', modelId: 'm1', path: 'Programs/yearly/tunel-app.toml', nonce, name: 'yearly', origin: ORIGIN, started: true, ...(manifest !== undefined ? { manifest } : {}) });
    }
    conn.dispose();
  });

  test('an open is signed, names its screen, and is answered by nonce', async () => {
    const { conn, events, frames, deliver } = await realConn();
    const nonce = conn.sendOpenApp('m1', 'Programs/yearly/tunel-app.toml', SCREEN);
    const f = frames()[0]!;
    expect(f.type).toBe('open_app');
    const body = f.body as { payload: string; sig: string };
    expect(Object.keys(body).sort()).toEqual(['payload', 'sig']);
    expect(JSON.parse(body.payload)).toEqual({
      action: 'open_app', model_id: 'm1', path: 'Programs/yearly/tunel-app.toml', screen: SCREEN, nonce,
      issued_at: expect.any(Number),
    });
    deliver({
      type: 'app_ready',
      body: { model_id: 'm1', path: 'Programs/yearly/tunel-app.toml', name: 'yearly', origin: ORIGIN, started: true, nonce },
    });
    expect(events).toContainEqual({
      kind: 'app-ready', modelId: 'm1', path: 'Programs/yearly/tunel-app.toml', nonce, name: 'yearly',
      origin: ORIGIN, started: true,
    });
    expect(events.some((e) => e.kind === 'frame')).toBe(false);
    conn.dispose();
  });

  test('a_boundary_refusal_ends_the_wait_with_its_sentence', async () => {
    vi.useFakeTimers();
    // A refusal for a session absent from the registry arrives on `control`.
    const a = await realConn();
    const n1 = a.conn.sendOpenApp('m1', 'Programs/yearly/tunel-app.toml', SCREEN);
    a.deliver({ type: 'refused', seq: 9, body: { command: 'open_app', because: 'stale' } });
    expect(a.events).toContainEqual({
      kind: 'app-refused-boundary', modelId: 'm1', path: 'Programs/yearly/tunel-app.toml', nonce: n1, reason: 'stale',
    });
    vi.advanceTimersByTime(60_000);
    expect(a.events.some((e) => e.kind === 'app-unanswered')).toBe(false);
    a.conn.dispose();

    // A refusal naming a registered session arrives in its trace channel.
    const b = await realConn();
    const n2 = b.conn.sendOpenApp('m1', 'Programs/yearly/tunel-app.toml', SCREEN);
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
      kind: 'app-refused-boundary', modelId: 'm1', path: 'Programs/yearly/tunel-app.toml', nonce: n2, reason: 'replayed',
    });
    b.conn.dispose();

    const s = appBoundaryRefused(opened('n1'), {
      kind: 'app-refused-boundary', modelId: 'm1', path: 'Programs/yearly/tunel-app.toml', nonce: 'n1', reason: 'stale',
    }).state;
    const root = mount();
    renderAppFrame(root, s.app!, noClose, HERE);
    const line = root.querySelector('[data-app-status]') as HTMLElement;
    expect(line.getAttribute('data-app-state')).toBe('boundary');
    expect(line.textContent).toBe('Couldn’t open the app. Try again.');
    expect(line.querySelector('[data-dismiss]')).not.toBeNull();
  });

  test('an_answer_for_an_older_open_is_ignored', async () => {
    const s = appOpenSent(reopenApp(opened('n1')).state, SCREEN, 'n2');
    expect(ready(s, 'n1', true)).toBe(s);
    expect(appRefused(s, {
      kind: 'app-refused', modelId: 'm1', path: 'Programs/yearly/tunel-app.toml', nonce: 'n1', reason: 'exited',
    }).state).toBe(s);
    expect(appUnanswered(s, {
      kind: 'app-unanswered', modelId: 'm1', path: 'Programs/yearly/tunel-app.toml', nonce: 'n1',
    }).state).toBe(s);
    expect(ready(s, 'n2', true).app?.origin).toBe(ORIGIN);

    const { conn, events, deliver } = await realConn();
    const old = conn.sendOpenApp('m1', 'Programs/yearly/tunel-app.toml', SCREEN);
    const now = conn.sendOpenApp('m1', 'Programs/yearly/tunel-app.toml', SCREEN);
    deliver({
      type: 'app_ready',
      body: { model_id: 'm1', path: 'Programs/yearly/tunel-app.toml', name: 'yearly', origin: ORIGIN, started: true, nonce: old },
    });
    expect(events.some((e) => e.kind === 'app-ready')).toBe(false);
    deliver({
      type: 'app_refused',
      body: { model_id: 'm1', path: 'Programs/yearly/tunel-app.toml', reason: 'bad-manifest', detail: 'name', nonce: now },
    });
    expect(events).toContainEqual({
      kind: 'app-refused', modelId: 'm1', path: 'Programs/yearly/tunel-app.toml', nonce: now,
      reason: 'bad-manifest', detail: 'name',
    });
    conn.dispose();
  });

  test('an open nobody answers is reported once, at its deadline', async () => {
    vi.useFakeTimers();
    const { conn, events } = await realConn({ appOpenTimeoutMs: 1000 });
    const nonce = conn.sendOpenApp('m1', 'Programs/yearly/tunel-app.toml', SCREEN);
    vi.advanceTimersByTime(999);
    expect(events.some((e) => e.kind === 'app-unanswered')).toBe(false);
    vi.advanceTimersByTime(1);
    expect(events.filter((e) => e.kind === 'app-unanswered')).toEqual([
      { kind: 'app-unanswered', modelId: 'm1', path: 'Programs/yearly/tunel-app.toml', nonce },
    ]);
    conn.dispose();
  });

  test('back_sends_close_app_with_the_screen_and_returns_where_it_came_from', async () => {
    const s = opened('n1');
    const t = fileBack(s);
    expect(t.effects).toEqual([{ kind: 'send-close-app', modelId: 'm1', path: 'Programs/yearly/tunel-app.toml', screen: SCREEN }]);
    expect(t.state.app).toBeUndefined();
    expect(t.state.files?.modelId).toBe('m1');
    expect(s.app?.from).toEqual({ kind: 'listing', folder: 'Programs/yearly' });

    const { conn, frames } = await realConn();
    conn.sendCloseApp('m1', 'Programs/yearly/tunel-app.toml', SCREEN);
    const f = frames()[0]!;
    expect(f.type).toBe('close_app');
    expect(f.body).toEqual({ model_id: 'm1', path: 'Programs/yearly/tunel-app.toml', screen: SCREEN });
    conn.dispose();
  });

  test('back_after_an_automatic_reopen_still_closes_the_screen_and_the_reopen_answer_is_accepted', () => {
    let s = ready(opened('n1'), 'n1', true);
    const reopened = reopenApp(s);
    expect(reopened.effects).toEqual([
      { kind: 'send-open-app', modelId: 'm1', path: 'Programs/yearly/tunel-app.toml', screen: SCREEN },
    ]);
    s = appOpenSent(reopened.state, SCREEN, 'n2');
    expect(s.app?.screen).toBe(SCREEN);
    s = ready(s, 'n2', true);
    expect(s.app?.generation).toBe(2);
    expect(fileBack(s).effects).toEqual([
      { kind: 'send-close-app', modelId: 'm1', path: 'Programs/yearly/tunel-app.toml', screen: SCREEN },
    ]);
  });
});


describe('tapping opens the app', () => {
  // Tapping an app-capable file must open the app view directly.
  const entry = (name: string, kind = 'file', size = 100) => ({ name, kind, size, modified: 0 });
  const handlers = () => ({
    onListDir: vi.fn(), onOpenFile: vi.fn(), onFileBack: vi.fn(), onJumpTo: vi.fn(), onReadWindow: vi.fn(),
    onReaderIdle: vi.fn(), onOpenPath: vi.fn(), onCloseFiles: vi.fn(),
  }) satisfies FilesHandlers;
  const filesView = (entries: FilesView['entries']): FilesView => ({
    modelId: 'm1', path: 'Programs/yearly', entries,
  });
  const tapRow = (root: HTMLElement, name: string): void =>
    (root.querySelector(`[data-entry="${name}"] .rowhit`) as HTMLElement).click();

  test('tapping_an_html_row_opens_the_app', () => {
    const h = handlers();
    const root = mount();
    renderFiles(root, filesView([entry('page.html', 'file', 900), entry('old.HTM', 'file', 10)]), h, 0);
    tapRow(root, 'page.html');
    tapRow(root, 'old.HTM');
    expect(h.onOpenFile.mock.calls).toEqual([
      ['m1', 'Programs/yearly/page.html', { kind: 'listing', folder: 'Programs/yearly' }, 900],
      ['m1', 'Programs/yearly/old.HTM', { kind: 'listing', folder: 'Programs/yearly' }, 10],
    ]);
  });

  test('tapping_tunel_app_toml_opens_the_app_with_the_row_path', () => {
    const h = handlers();
    const root = mount();
    renderFiles(root, filesView([entry('app', 'dir'), entry('tunel-app.toml', 'file', 214)]), h, 0);
    tapRow(root, 'tunel-app.toml');
    expect(h.onOpenFile.mock.calls).toEqual([['m1', 'Programs/yearly/tunel-app.toml', { kind: 'listing', folder: 'Programs/yearly' }, 214]]);
    const g = handlers();
    const other = mount();
    renderFiles(other, filesView([entry('tunel-app.toml', 'dir')]), g, 0);
    tapRow(other, 'tunel-app.toml');
    expect(g.onOpenFile).not.toHaveBeenCalled();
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
    for (const row of root.querySelectorAll('[data-entry]')) {
      expect(row.querySelectorAll('button'), row.getAttribute('data-entry') ?? '').toHaveLength(1);
    }
  });

  test('a_pdf_row_still_hands_off', () => {
    const h = handlers();
    const root = mount();
    renderFiles(root, filesView([entry('paper.pdf', 'file', 1_887_437), entry('notes.md', 'file', 12)]), h, 0);
    tapRow(root, 'paper.pdf');
    expect(h.onOpenFile).toHaveBeenCalledWith('m1', 'Programs/yearly/paper.pdf', { kind: 'listing', folder: 'Programs/yearly' }, 1_887_437);
    tapRow(root, 'notes.md');
    expect(h.onOpenFile).toHaveBeenCalledWith('m1', 'Programs/yearly/notes.md', { kind: 'listing', folder: 'Programs/yearly' }, 12);
  });
});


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

async function openAppFromFiles(row = 'tunel-app.toml', lonePage = false): Promise<{ root: HTMLElement; screen: string }> {
  document.body.innerHTML = '<div id="app"></div>';
  const { run, initialStartup } = await import('../src/app.js');
  await initialStartup;
  const root = mount();
  const keys = generateDeviceKeys();
  const state = { serverPubHex: 'ab'.repeat(32), deviceId: keys.deviceId, wsUrl: 'wss://10.7.0.1/ws' };
  // The editor module from source, as the walkthrough uses it.
  running = await run(state, keys, new TraceCache(512), root, {
    loadEditor: () => Promise.resolve({ mountEditor, langFor }),
  });
  mocks.onCb!({ kind: 'status', state: 'live' });
  mocks.onCb!({ kind: 'frame', frame: modelsFrame([ROW]) });
  await vi.waitFor(() => expect(root.querySelector('[data-resident-open="m1"]')).not.toBeNull());
  (root.querySelector('[data-resident-open="m1"]') as HTMLElement).click();
  (root.querySelector('[data-open-files="m1"]') as HTMLElement).click();
  await vi.waitFor(() => expect(root.querySelector('[data-files-shell]')).not.toBeNull());
  mocks.onCb!({ kind: 'file-listing', modelId: 'm1', path: 'Programs/yearly', entries: lonePage ? [LISTING[0]!] : LISTING });
  (root.querySelector(`[data-entry="${row}"] .rowhit`) as HTMLElement).click();
  expect(root.querySelector('[data-app-shell]')).not.toBeNull();
  expect(mocks.opens).toHaveLength(1);
  mocks.reads = [];
  mocks.writes = [];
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
    // Keep the frame while reopening, but accept only the reopen's nonce. A stale
    // first-open answer must not reload it.
    expect(root.querySelector('iframe[data-app-frame]')).toBe(frame);
    answer('o1', true);
    expect(frame.getAttribute('data-app-generation')).toBe('1');
    answer('o2', true);
    expect(root.querySelector('iframe[data-app-frame]')).toBe(frame);
    expect(frame.getAttribute('data-app-generation')).toBe('2');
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
    answer('o2', true);
    expect(root.querySelector('iframe[data-app-frame]')?.getAttribute('data-app-generation')).toBe('2');
    mocks.onCb!({ kind: 'status', state: 'live' });
    expect(mocks.opens).toHaveLength(2);
  });

  // Page visibility can return before a disconnected phone reconnects. Defer the reopen
  // until the link returns so visibility does not send into a dead transport or
  // duplicate the reconnect open.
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
    // The link is asked to connect again at once, rather than wait out a
    // socket the phone held while away.
    expect(mocks.retries).toBe(1);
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

// Open app-capable files with the App switch on. Off reads source while retaining the
// app frame. Keep both the frame node and `src` unchanged across toggles to preserve
// typed app state. Unit tests inspect that prerequisite. The WebKit story types into a
// real page to verify retained input.
// Use a toggle for app-capable files: open the app with it on and show source when off.
// Pages and app manifests
// qualify through `opensAsApp`. Other files continue to use the reader or PDF handoff.

const sourcePane = (root: HTMLElement): HTMLElement | null =>
  root.querySelector('[data-app-source-pane]');
const appShellOf = (root: HTMLElement): HTMLElement =>
  root.querySelector('[data-app-shell]') as HTMLElement;
const tap = (root: HTMLElement, sel: string): void =>
  (root.querySelector(sel) as HTMLElement).click();
/** The helper requires exactly one switch so queries cannot select a hidden duplicate.
 */
function appSwitch(root: HTMLElement): HTMLInputElement {
  const all = root.querySelectorAll('[data-app-switch]');
  expect(all).toHaveLength(1);
  return all[0] as HTMLInputElement;
}
/** Check hidden ancestors as well as the node because a child can lack `hidden` inside a
 * hidden pane.
 */
function shown(node: Element | null): boolean {
  for (let n = node as HTMLElement | null; n; n = n.parentElement) if (n.hidden) return false;
  return node !== null;
}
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

/** The editor holding the page, once the bundle has loaded and the page arrived. */
async function sourceEditor(root: HTMLElement) {
  await vi.waitFor(() => expect(editorIn(root, 'm1', PAGE)).not.toBeNull());
  return editorIn(root, 'm1', PAGE)!;
}

describe('the App switch', () => {
  test.each([false, true])('viewport follows page and Source for manifest %s', async (manifest) => {
    const meta = document.createElement('meta');
    meta.name = 'viewport';
    meta.content = VIEWPORT_LOCKED;
    document.head.appendChild(meta);
    try {
      const { root } = await openAppFromFiles('page.html', true);
      expect(meta.content).toBe(VIEWPORT_LOCKED);
      mocks.onCb!({ kind: 'app-ready', modelId: 'm1', path: PAGE, nonce: 'o1', name: 'page', origin: ORIGIN, started: true, manifest });
      expect(meta.content).toBe(manifest ? VIEWPORT_LOCKED : VIEWPORT_ZOOMABLE);
      appOff(root);
      expect(meta.content).toBe(VIEWPORT_LOCKED);
      appOn(root);
      expect(meta.content).toBe(manifest ? VIEWPORT_LOCKED : VIEWPORT_ZOOMABLE);
      tap(root, '[data-app-back]');
      expect(meta.content).toBe(VIEWPORT_LOCKED);
    } finally { meta.remove(); }
  }); // mutation: rerender skips applyViewport
  test('the_switch_is_on_at_opening_labelled_app_at_the_right_of_the_bar', async () => {
    const { root } = await openAppFromFiles('page.html');
    answer('o1', true);
    const sw = appSwitch(root);
    expect(sw.tagName).toBe('INPUT');
    expect(sw.type).toBe('checkbox');
    expect(sw.getAttribute('role')).toBe('switch');
    expect(sw.checked).toBe(true);
    expect(shown(sw)).toBe(true);
    const label = sw.closest('label') as HTMLLabelElement;
    expect(label.textContent).toBe('App');
    expect(label.querySelector('.scripts-track .scripts-knob')).not.toBeNull();
    const bar = sw.closest('[data-session-top]') as HTMLElement;
    expect(bar.firstElementChild?.hasAttribute('data-app-back')).toBe(true);
    expect(bar.lastElementChild?.contains(sw)).toBe(true);
    expect(root.querySelector('[data-app-source]')).toBeNull();
    expect(root.querySelector('[data-app-source-back]')).toBeNull();
    expect(bar.querySelector('.btn')).toBeNull();
    expect(root.textContent).not.toContain('Source');
    expect(root.querySelectorAll('[data-app-back]')).toHaveLength(1);
  });

  test('turning_it_off_shows_the_page_in_the_editor_on_the_same_frame_and_on_returns_to_the_app', async () => {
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
      // The editor loads the whole file: it asks for the next window itself.
      pageWindow(0, '<h1>Exercise</h1>\n', 40);
      expect(mocks.reads.at(-1)).toEqual({ modelId: 'm1', path: PAGE, offset: 18 });
      pageWindow(18, '<input id="answer">\n', 38);
      const editor = await sourceEditor(root);
      expect(editor.text()).toBe('<h1>Exercise</h1>\n<input id="answer">\n');
      const pane = sourcePane(root)!;
      expect(pane.querySelectorAll('[data-app-bar]')).toHaveLength(1);
      expect(appSwitch(root).checked).toBe(false);
      expect(shown(appSwitch(root))).toBe(true);
      expect(shown(root.querySelector('[data-app-back]'))).toBe(true);
      // Retain the connected frame while hidden so toggling back preserves app state.
      expect(appShellOf(root).hidden).toBe(true);
      expect(root.querySelector('iframe[data-app-frame]')).toBe(frame);
      expect(frame.isConnected).toBe(true);
      mocks.onCb!({ kind: 'frame', frame: modelsFrame([{ ...ROW, last_activity: ROW.last_activity + 1 }]) });
      expect(sourcePane(root)).toBe(pane);
      expect(editorIn(root, 'm1', PAGE)).toBe(editor);

      appOn(root);
      expect(mocks.writes).toEqual([]);
      expect(sourcePane(root)).toBeNull();
      expect(appShellOf(root).hidden).toBe(false);
      expect(appSwitch(root).checked).toBe(true);
      expect(root.querySelector('iframe[data-app-frame]')).toBe(frame);
      expect(frame.getAttribute('src')).toBe(src);
      expect(w.srcSets()).toBe(1);
      expect((root.querySelector('[data-app-title]') as HTMLElement).textContent).toBe('yearly');
      expect(root.querySelector('[data-editor-host]')).toBeNull();
      expect(root.querySelector('[data-files-shell]')).toBeNull();
      expect(mocks.closes).toEqual([]);
      appOff(root);
      expect(mocks.reads.at(-1)).toEqual({ modelId: 'm1', path: PAGE, offset: 0 });
    } finally {
      w.restore();
    }
  });

  test('turning_it_on_after_an_edit_saves_the_page_first', async () => {
    const { root } = await openAppFromFiles('page.html');
    answer('o1', true);
    appOff(root);
    pageWindow(0, '<p>hello</p>\n', 13);
    const editor = await sourceEditor(root);
    editor.insertAtCursor('<!-- note -->');
    appOn(root);
    expect(mocks.writes).toHaveLength(1);
    expect(mocks.writes[0]).toMatchObject({ modelId: 'm1', path: PAGE, part: 0, parts: 1, text: '<!-- note --><p>hello</p>\n' });
    // The leave waits for the answer, on the source, read-only.
    expect(sourcePane(root)).not.toBeNull();
    mocks.onCb!({ kind: 'file-write', modelId: 'm1', path: PAGE, uploadId: mocks.writes[0]!.uploadId, part: 0, outcome: 'saved' });
    expect(sourcePane(root)).toBeNull();
    expect(appSwitch(root).checked).toBe(true);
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

  // Back exits the app even while source is shown. It must not require an extra step
  // through app mode, and it saves an edit first.
  test('back_leaves_the_app_with_the_switch_off_and_saves_first', async () => {
    const { root, screen } = await openAppFromFiles('page.html');
    answer('o1', true);
    appOff(root);
    pageWindow(0, '<p>hello</p>\n', 13);
    const editor = await sourceEditor(root);
    const back = root.querySelector('[data-app-back]') as HTMLElement;
    expect(shown(back)).toBe(true);
    expect(back.textContent).toBe('Files');
    editor.insertAtCursor('x');
    back.click();
    expect(mocks.writes).toHaveLength(1);
    expect(mocks.closes).toEqual([]);
    mocks.onCb!({ kind: 'file-write', modelId: 'm1', path: PAGE, uploadId: mocks.writes[0]!.uploadId, part: 0, outcome: 'saved' });
    expect(mocks.closes).toEqual([{ modelId: 'm1', path: PAGE, screen }]);
    expect(root.querySelector('[data-app-shell]')).toBeNull();
    expect(sourcePane(root)).toBeNull();
    expect(root.querySelector('[data-app-switch]')).toBeNull();
    const files = root.querySelector('[data-files-shell]') as HTMLElement;
    expect(files.getAttribute('data-files-mode')).toBe('listing');
    expect(root.querySelector('[data-editor-host]')).toBeNull();
  });

  test('back_with_the_switch_off_and_nothing_typed_leaves_at_once', async () => {
    const { root, screen } = await openAppFromFiles('page.html');
    answer('o1', true);
    appOff(root);
    pageWindow(0, '<p>hello</p>\n', 13);
    await sourceEditor(root);
    tap(root, '[data-app-back]');
    expect(mocks.writes).toEqual([]);
    expect(mocks.closes).toEqual([{ modelId: 'm1', path: PAGE, screen }]);
    expect(root.querySelector('[data-files-shell]')?.getAttribute('data-files-mode')).toBe('listing');
  });

  // Reset native checkbox changes until navigation state updates. Otherwise the switch
  // could display source mode while the app is still visible.
  test('the_switch_follows_the_state_not_the_tap', () => {
    const root = mount();
    const app = ready(opened('n1'), 'n1', true).app!;
    const asked: boolean[] = [];
    const h = { ...noClose, onEditorSwitch: (on: boolean) => { asked.push(on); } };
    renderAppFrame(root, app, h, HERE);
    appSwitch(root).click();
    expect(asked).toEqual([false]);
    expect(appSwitch(root).checked).toBe(true);
    expect(sourcePane(root)).toBeNull();
    renderAppFrame(root, { ...app, source: { loading: true } }, h, HERE);
    expect(appSwitch(root).checked).toBe(false);
    appSwitch(root).click();
    expect(asked).toEqual([false, true]);
    expect(appSwitch(root).checked).toBe(false);
    expect(sourcePane(root)).not.toBeNull();
    renderAppFrame(root, app, h, HERE);
    expect(appSwitch(root).checked).toBe(true);
    expect(sourcePane(root)).toBeNull();
    expect(appShellOf(root).hidden).toBe(false);
  });

  test('a_page_too_large_to_edit_is_read_in_the_reader_and_on_closes_it', async () => {
    const { root } = await openAppFromFiles('page.html');
    answer('o1', true);
    appOff(root);
    pageWindow(0, '<p>big</p>\n', EDIT_MAX_BYTES + 1);
    const pane = sourcePane(root)!;
    expect(pane.querySelector(`[data-reader="${PAGE}"]`)?.textContent).toContain('<p>big</p>');
    expect(pane.querySelector('[data-too-large-to-edit]')?.textContent).toBe('This file is too large to edit.');
    expect(root.querySelector('[data-editor-host]')).toBeNull();
    expect(appSwitch(root).checked).toBe(false);
    appOn(root);
    expect(sourcePane(root)).toBeNull();
    expect(appShellOf(root).hidden).toBe(false);
    expect(appSwitch(root).checked).toBe(true);
  });

  test('a_refused_source_and_a_late_answer_leave_the_switch_consistent', async () => {
    const { root } = await openAppFromFiles('page.html');
    answer('o1', true);
    appOff(root);
    mocks.onCb!({
      kind: 'file-window', modelId: 'm1', path: PAGE, total: 5_000_000, offset: 0, length: 0, text: '',
      refused: 'too_large',
    });
    expect(sourcePane(root)!.querySelector('[data-reader-refused="too_large"]')?.textContent)
      .toBe('This file is too large to open.');
    expect(appSwitch(root).checked).toBe(false);
    appOn(root);
    appOff(root);
    appOn(root);
    pageWindow(0, '<p>late</p>\n', 12);
    mocks.onCb!({ kind: 'read-unanswered', modelId: 'm1', path: PAGE });
    expect(sourcePane(root)).toBeNull();
    expect(appShellOf(root).hidden).toBe(false);
    expect(appSwitch(root).checked).toBe(true);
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
    tap(root, '[data-app-back]');
    expect(root.querySelector('[data-files-shell]')?.getAttribute('data-files-mode')).toBe('listing');
    expect(root.querySelector('[data-files-error]')).toBeNull();

    const t = openFile(fileListing(openFiles(initialNavigation, 'm1', 'Programs/yearly').state, {
      kind: 'file-listing', modelId: 'm1', path: 'Programs/yearly', entries: LISTING,
    }).state, 'm1', PAGE, { kind: 'listing', folder: 'Programs/yearly' }, { screen: SCREEN }).state;
    const closed = showRendered(showRendered(t, false).state, true, { dirty: false, text: '', save: null }).state;
    expect(closed.editor).toBeUndefined();
    expect(fileWindow(closed, {
      kind: 'file-window', modelId: 'm1', path: PAGE, total: 12, offset: 0, length: 12, text: '<p>late</p>\n',
    }).state).toBe(closed);
    expect(readUnanswered(closed, { kind: 'read-unanswered', modelId: 'm1', path: PAGE }).state).toBe(closed);
  });

  // A source read can finish after source and app screens close. Ignore its answer,
  // timeout and queued follow-up so they cannot replace the explorer listing.
  test('a_late_source_answer_after_closing_the_app_is_ignored', async () => {
    const { root } = await openAppFromFiles('page.html');
    answer('o1', true);
    appOff(root);
    appOn(root);
    tap(root, '[data-app-back]');
    pageWindow(0, '<p>late</p>\n', 12);
    mocks.onCb!({ kind: 'read-queue-released', modelId: 'm1', path: PAGE, offset: 12 });
    mocks.onCb!({ kind: 'read-unanswered', modelId: 'm1', path: PAGE });
    const files = root.querySelector('[data-files-shell]') as HTMLElement;
    expect(files.getAttribute('data-files-mode')).toBe('listing');
    expect(root.querySelector('[data-reader]')).toBeNull();
    expect(root.querySelector('[data-files-error]')).toBeNull();
    expect(files.textContent).not.toContain('Loading');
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
      expect(diagnostic.mock.calls).toEqual([['a file window could not be read: bad']]);
    } finally {
      diagnostic.mockRestore();
    }
  });

  // The reader fallback over the app routes its windows to `app.source`,
  // never to the listing Back must restore.
  test('source_too_large_to_edit_never_changes_the_listing_underneath', () => {
    const listed = fileListing(openFiles(initialNavigation, 'm1', 'Programs/yearly').state, {
      kind: 'file-listing', modelId: 'm1', path: 'Programs/yearly', entries: LISTING,
    }).state;
    let s = appOpenSent(openFile(listed, 'm1', PAGE, { kind: 'listing', folder: 'Programs/yearly' }, { screen: SCREEN }).state, SCREEN, 'n1');
    const listing = s.files;
    const opened = showRendered(s, false);
    expect(opened.effects).toEqual([{ kind: 'send-read', modelId: 'm1', path: PAGE, offset: 0 }]);
    s = editorWindow(opened.state, {
      kind: 'file-window', modelId: 'm1', path: PAGE, total: EDIT_MAX_BYTES + 300, offset: 0, length: 100, text: 'a'.repeat(100),
    }).state;
    expect(s.editor).toBeUndefined();
    expect(s.app?.source?.file?.tooLargeToEdit).toBe(true);
    expect(s.files).toBe(listing);
    const win = (offset: number, ch: string, refused?: string) => (x: NavigationState) => fileWindow(x, {
      kind: 'file-window', modelId: 'm1', path: PAGE, total: EDIT_MAX_BYTES + 300, offset,
      length: refused ? 0 : 100, text: refused ? '' : ch.repeat(100), ...(refused ? { refused } : {}),
    });
    const steps: [string, (x: NavigationState) => Transition<NavigationState>][] = [
      ['a refill asked for', (x) => readWindow(x, { modelId: 'm1', path: PAGE, offset: 100 })],
      ['the next window', win(100, 'b')],
      ['the reader at rest', (x) => readerIdle(x, {
        modelId: 'm1', path: PAGE, keepNear: 'top', heights: [{ offset: 0, height: 40 }],
      })],
      ['a jump', (x) => readJump(x, { modelId: 'm1', path: PAGE, offset: 200 })],
      ['the jump answered', win(200, 'c')],
      ['a silence', (x) => readUnanswered(x, { kind: 'read-unanswered', modelId: 'm1', path: PAGE })],
      ['an unreadable answer', (x) => filesError(x)],
    ];
    for (const [what, step] of steps) {
      const before = s.app?.source;
      const t = step(s);
      s = t.state;
      expect(s.files, what).toBe(listing);
      expect(s.app?.source, what).not.toBe(before);
      for (const eff of t.effects) expect(eff.kind, what).not.toBe('save-explorer-location');
    }
    s = showRendered(s, true).state;
    expect(s.app?.source).toBeUndefined();
    expect(fileBack(s).state.files).toBe(listing);
  });
});

// Use `opensAsApp` for path links as for row taps: pages and app manifests open with
// the App switch on, and other paths open in the explorer.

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
    // Draw synchronously while sends are refused. Polling could include another
    // legitimate redraw and obscure an immediate retry.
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
    // Continue draining successful resolution batches after navigation leaves the
    // conversation.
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
      expect(mocks.reads).toEqual([]);
      expect(appSwitch(root).checked).toBe(true);
      // Back returns to the conversation when it opened the app, and sends the screen's
      // close request.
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
  ])('a link to %s opens it in the editor, and Back returns to the chat', async (_what, p) => {
    const root = await conversationWithLinks([p]);
    tap(root, `[data-path-link="${p}"]`);
    expect(mocks.opens).toEqual([]);
    expect(root.querySelector('[data-app-shell]')).toBeNull();
    expect(root.querySelector('[data-files-shell]')).toBeNull();
    expect(root.querySelector(`[data-editor-screen][data-editor-path="${p}"]`)).not.toBeNull();
    expect(mocks.reads).toEqual([{ modelId: 'm1', path: p, offset: 0 }]);
    const back = root.querySelector('[data-file-back]') as HTMLElement;
    expect(back.textContent).toBe('Chat');
    back.click();
    expect(root.querySelector('[data-editor-screen]')).toBeNull();
    expect(root.querySelector(`[data-path-link="${p}"]`)).not.toBeNull();
  });
});


// Resolve a filesystem path because this test's document URL points at the tunnel.
// Resolving relative to `import.meta.url` would not produce a file URL.
const REPO = path.resolve(__dirname, '../..');

const constants = JSON.parse(readFileSync(path.join(REPO, 'crates/tunel-cp/tests/constants.json'), 'utf8'));
const proto = JSON.parse(readFileSync(path.join(REPO, 'crates/proto/tests/constants.json'), 'utf8'));

describe('constants', () => {
  test('the_open_deadline_exceeds_the_worst_case_open', async () => {
    const { appOpenTimeoutMs } = await vi.importActual<typeof import('../src/connection/conn.js')>('../src/connection/conn.js');
    const grace = constants.app_stop_grace_ms;
    const stopMargin = constants.app_stop_margin_ms;
    const query = constants.app_query_deadline_ms;
    const start = constants.app_start_deadline_ms;
    const interfaceCheck = constants.app_interface_deadline_ms;
    const privateTmpCheck = constants.private_tmp_query_deadline_ms;
    const ready = constants.app_ready_deadline_ms;
    const probe = constants.app_probe_timeout_ms;
    const poll = constants.app_ready_poll_ms;
    const redirects = constants.app_max_redirects;

    // Budget stop grace plus command margin, then a state query if the stop reports
    // failure.
    const stop = grace + stopMargin + query;
    const worst =
      stop                        // An earlier Back may still hold the open lock while
                                  // stopping.
      + query                     // Query whether the current app can be reused.
      + stop                      // Stop the previous app.
      + query                     // Query for a remaining unit.
      + stop                      // Stop any remaining unit.
      + interfaceCheck + privateTmpCheck // Launch prerequisites run sequentially.
      + start                     // Wait for systemd-run to report start.
      + ready + poll + probe + query // Include ready-loop work and the last poll's
                                     // overshoot.
      + probe                     // Probe non-loopback addresses concurrently.
      + (redirects + 1) * probe   // Probe the entry and every redirect.
      + stop;                     // Stop after failed verification before replying.
    expect(appOpenTimeoutMs).toBeGreaterThan(worst);
    expect(appOpenTimeoutMs).toBe(150000);
  });

  test('the app port range matches proto', () => {
    expect([APP_PORT_LO, APP_PORT_HI]).toEqual([proto.app_ports.lo, proto.app_ports.hi]);
  });
});

// A `.tex` file opens on its PDF only when its sibling is confirmed. A lookup
// that gets no usable answer must not leave the operator on Loading with no
// way to edit: the editor shows at once, and a later confirming answer
// offers the App switch, off, without changing the view.
describe('a .tex file whose PDF lookup fails', () => {
  test('a busy answer shows the editor, and a later answer offers the switch, off', async () => {
    document.body.innerHTML = '<div id="app"></div>';
    const { run, initialStartup } = await import('../src/app.js');
    await initialStartup;
    const root = mount();
    const keys = generateDeviceKeys();
    const state = { serverPubHex: 'ab'.repeat(32), deviceId: keys.deviceId, wsUrl: 'wss://10.7.0.1/ws' };
    running = await run(state, keys, new TraceCache(512), root, {
      loadEditor: () => Promise.resolve({ mountEditor, langFor }),
    });
    mocks.onCb!({ kind: 'status', state: 'live' });
    mocks.onCb!({ kind: 'frame', frame: modelsFrame([ROW]) });
    await vi.waitFor(() => expect(root.querySelector('[data-resident-open="m1"]')).not.toBeNull());
    (root.querySelector('[data-resident-open="m1"]') as HTMLElement).click();
    (root.querySelector('[data-open-files="m1"]') as HTMLElement).click();
    await vi.waitFor(() => expect(root.querySelector('[data-files-shell]')).not.toBeNull());
    mocks.onCb!({
      kind: 'file-listing', modelId: 'm1', path: 'paper',
      entries: [{ name: 'intro.tex', kind: 'file', size: 22, modified: 1 }],
    });
    const before = mocks.resolves.length;
    (root.querySelector('[data-entry="intro.tex"] .rowhit') as HTMLElement).click();
    const text = '\\section{Introduction}\n';
    mocks.onCb!({ kind: 'file-window', modelId: 'm1', path: 'paper/intro.tex', total: text.length, offset: 0, length: text.length, text });
    await vi.waitFor(() => expect(mocks.resolves.length).toBeGreaterThan(before));
    const ask = mocks.resolves.at(-1)!;
    expect(ask.candidates).toEqual(['paper/intro.pdf']);
    // Opened on App, waiting for the PDF.
    expect(root.querySelector('[data-file-body]')?.getAttribute('data-file-view')).toBe('rendered');

    mocks.onCb!({ kind: 'resolve-paths', modelId: 'm1', nonce: ask.nonce, answer: { nonce: ask.nonce, busy: true } });
    await vi.waitFor(() => expect(root.querySelector('[data-editor-host] .cm-content')).not.toBeNull());
    expect(root.querySelector('[data-file-body]')?.getAttribute('data-file-view')).toBe('editor');
    expect(editorIn(root, 'm1', 'paper/intro.tex')?.text()).toBe(text);
    expect(root.querySelector('[data-file-switch]')?.closest('label')?.isConnected ?? false, 'no switch yet').toBe(false);

    mocks.onCb!({ kind: 'status', state: 'live' });
    await vi.waitFor(() => expect(mocks.resolves.at(-1)!.nonce).not.toBe(ask.nonce));
    const again = mocks.resolves.at(-1)!;
    expect(again.candidates).toEqual(['paper/intro.pdf']);
    mocks.onCb!({ kind: 'resolve-paths', modelId: 'm1', nonce: again.nonce, answer: { nonce: again.nonce, results: [{ path: 'paper/intro.pdf' }] } });
    const sw = root.querySelector('[data-file-switch]') as HTMLInputElement;
    expect(sw.closest('label')!.isConnected, 'the switch is offered').toBe(true);
    expect(sw.checked, 'off').toBe(false);
    expect(root.querySelector('[data-file-body]')?.getAttribute('data-file-view')).toBe('editor');
    expect(mocks.previews.filter((p) => p.path === 'paper/intro.pdf'), 'no PDF asked for until App is on').toEqual([]);
  });
});

// Edits are held only in memory. Hiding the app (it may be evicted) and a
// deploy reload are leaves that save in place: the save starts, and the
// file stays open in the editor.
describe('saving in place when the app is hidden or reloaded', () => {
  const TEXT = 'first line\n';
  let reloads = 0;

  async function editing(opened = TEXT): Promise<HTMLElement> {
    document.body.innerHTML = '<div id="app"></div>';
    sessionStorage.removeItem('tunel-reloaded-for-build');
    reloads = 0;
    const { run, initialStartup } = await import('../src/app.js');
    await initialStartup;
    const root = mount();
    const keys = generateDeviceKeys();
    const state = { serverPubHex: 'ab'.repeat(32), deviceId: keys.deviceId, wsUrl: 'wss://10.7.0.1/ws' };
    running = await run(state, keys, new TraceCache(512), root, {
      loadEditor: () => Promise.resolve({ mountEditor, langFor }),
      reload: () => { reloads += 1; },
    });
    mocks.onCb!({ kind: 'status', state: 'live' });
    mocks.onCb!({ kind: 'frame', frame: modelsFrame([ROW]) });
    await vi.waitFor(() => expect(root.querySelector('[data-resident-open="m1"]')).not.toBeNull());
    (root.querySelector('[data-resident-open="m1"]') as HTMLElement).click();
    (root.querySelector('[data-open-files="m1"]') as HTMLElement).click();
    await vi.waitFor(() => expect(root.querySelector('[data-files-shell]')).not.toBeNull());
    mocks.onCb!({
      kind: 'file-listing', modelId: 'm1', path: 'notes',
      entries: [{ name: 'todo.txt', kind: 'file', size: opened.length, modified: 1 }],
    });
    (root.querySelector('[data-entry="todo.txt"] .rowhit') as HTMLElement).click();
    mocks.onCb!({ kind: 'file-window', modelId: 'm1', path: 'notes/todo.txt', total: opened.length, offset: 0, length: opened.length, text: opened });
    await vi.waitFor(() => expect(editorIn(root, 'm1', 'notes/todo.txt')?.text()).toBe(opened));
    mocks.writes = [];
    editorIn(root, 'm1', 'notes/todo.txt')!.insertAtCursor('typed ');
    return root;
  }

  function hide(): void {
    Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => 'hidden' });
    try { document.dispatchEvent(new Event('visibilitychange')); } finally {
      Reflect.deleteProperty(document, 'visibilityState');
    }
  }

  function saved(): void {
    const w = mocks.writes.at(-1)!;
    mocks.onCb!({
      kind: 'file-write', modelId: 'm1', path: 'notes/todo.txt', uploadId: w.uploadId, part: w.part, outcome: 'saved',
    });
  }

  test('hiding the app with a changed file sends the save, and the file stays open and clean', async () => {
    const root = await editing();
    hide();
    expect(mocks.writes).toHaveLength(1);
    expect(mocks.writes[0]).toMatchObject({ path: 'notes/todo.txt', text: `typed ${TEXT}`, part: 0, parts: 1 });
    expect(root.querySelector('[data-editor-screen]')).not.toBeNull();
    saved();
    const handle = editorIn(root, 'm1', 'notes/todo.txt')!;
    expect(handle.text()).toBe(`typed ${TEXT}`);
    expect(handle.isDirty()).toBe(false);
    expect(root.querySelector('[data-editor-screen]')).not.toBeNull();
    hide();
    expect(mocks.writes).toHaveLength(1);
    handle.insertAtCursor('more ');
    hide();
    expect(mocks.writes).toHaveLength(2);
    expect(mocks.writes[1]!.text).toBe(`typed more ${TEXT}`);
  });

  // The fresh read for the version on disk starts from an empty document. A
  // file that was empty when opened must still get a fresh editor, or the
  // disk text is appended to the operator's.
  test('an empty file saved on hide, then Use the version on disk, shows exactly the disk text', async () => {
    const root = await editing('');
    hide();
    expect(mocks.writes).toHaveLength(1);
    const w = mocks.writes[0]!;
    mocks.onCb!({
      kind: 'file-write', modelId: 'm1', path: 'notes/todo.txt', uploadId: w.uploadId, part: 0, outcome: 'changed', sha256: 'f'.repeat(64),
    });
    await vi.waitFor(() => expect(root.querySelector('[data-file-disk]')).not.toBeNull());
    mocks.reads = [];
    (root.querySelector('[data-file-disk]') as HTMLElement).click();
    expect(mocks.reads).toEqual([{ modelId: 'm1', path: 'notes/todo.txt', offset: 0 }]);
    const disk = 'written by the resident\n';
    mocks.onCb!({ kind: 'file-window', modelId: 'm1', path: 'notes/todo.txt', total: disk.length, offset: 0, length: disk.length, text: disk });
    await vi.waitFor(() => expect(editorIn(root, 'm1', 'notes/todo.txt')?.text()).toBe(disk));
    expect(editorIn(root, 'm1', 'notes/todo.txt')!.isDirty()).toBe(false);
  });

  test('a deploy reload with a changed file sends the save, and reloads only once it is answered', async () => {
    const root = await editing();
    mocks.onCb!({
      kind: 'frame', frame: {
        v: 1, channel: 'update', seq: 1, ts: 1, type: 'deploy_result', content_type: 'application/json',
        body: { request_id: 'req-1', serial: 3, outcome: 'awaiting_commit', message: '', candidate_build: 'tunel-shell-bbbbbbbbbbbb' },
      },
    });
    await vi.waitFor(() => expect(mocks.writes).toHaveLength(1));
    expect(mocks.writes[0]).toMatchObject({ path: 'notes/todo.txt', text: `typed ${TEXT}` });
    for (let i = 0; i < 10; i += 1) await Promise.resolve();
    expect(reloads).toBe(0);
    saved();
    await vi.waitFor(() => expect(reloads).toBe(1));
    expect(editorIn(root, 'm1', 'notes/todo.txt')!.isDirty()).toBe(false);
  });
});

// Mutation: omit the disclosure and put the parser/error detail on the main line.
test.each([
  ['bad-manifest', 'The app’s settings file has a mistake.', 'The app’s tunel-app.toml could not be read. Fix it, then open the app again.'],
  ['start-failed', 'The app’s command could not be started.', 'The app’s command failed with this error.'],
] as const)('an app %s keeps raw detail behind the triangle across redraws', (reason, sentence, lead) => {
  const detail = 'command: invalid <value>\nline 3';
  const v = view({ openNonce: 'detail-' + reason, origin: undefined, refused: { reason, detail } });
  const root = mount();
  renderAppFrame(root, v, noClose, HERE);
  const line = root.querySelector('[data-app-status]')!;
  const disclosure = line.querySelector<HTMLDetailsElement>('.s-main > details.unfold')!;
  expect(disclosure).not.toBeNull();
  expect(disclosure.open).toBe(false);
  expect(disclosure.querySelector('summary')?.textContent).toBe(sentence);
  expect(disclosure.querySelector('[data-unfold-text]')?.textContent).toBe(lead + '\n\n' + detail);
  expect(line.lastElementChild?.hasAttribute('data-dismiss')).toBe(true);
  disclosure.open = true;
  disclosure.dispatchEvent(new Event('toggle'));
  renderAppFrame(root, { ...v, name: 'New name' }, noClose, HERE);
  expect(root.querySelector('details')).toBe(disclosure);
  expect(disclosure.open).toBe(true);
  renderAppFrame(root, { ...v, openNonce: 'next-' + reason }, noClose, HERE);
  expect(root.querySelector<HTMLDetailsElement>('details')?.open).toBe(false);
});
