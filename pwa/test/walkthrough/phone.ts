// Mount the real app with a Noise session to the real server. Calling `run()`
// exercises routing, connection, cache and views together. Direct view tests
// allowed four controls to pass tests while their actions did nothing.
import 'fake-indexeddb/auto';
import '../helpers/jsdom-ranges.js';
import { Agent, setGlobalDispatcher } from 'undici';
import { Conn, type ConnEvent } from '../../src/connection/conn.js';
import { generateDeviceKeys, type DeviceKeys } from '../../src/identity.js';
import { TraceCache } from '../../src/cache.js';
import { wsTransport } from '../integration/ws-transport.js';
import { slide as slideTrack, tapKnob as brushTrack } from '../gesture.js';
import { stateWord } from '../../src/views/parts.js';
import { RESIDENT_START_WAIT_MS, until, type Stack } from './server.js';
import { testWindow } from '../helpers/test-window.js';

// Keep the document's `WebSocket`. The app accepts frames only when
// `ev.data instanceof ArrayBuffer`, and Node's ArrayBuffer is a different
// intrinsic. Substituting Node's socket silently drops every frame and leaves
// the handshake pending.
//
// Wrap the document's constructor to retain socket references for `dropLink()`.
// The app creates its `Conn` internally and does not return it. These remain
// real jsdom sockets over loopback, with no transport substitution.
const RealWebSocket = globalThis.WebSocket;
// Select each phone's storage on open or reload. A shared jsdom store would
// merge separate devices. These stories activate one phone at a time.
let activeStorage = new Map<string, string>();
Object.defineProperty(globalThis, 'localStorage', {
  configurable: true,
  value: {
    getItem: (k: string) => activeStorage.get(k) ?? null,
    setItem: (k: string, v: string) => { activeStorage.set(k, String(v)); },
    removeItem: (k: string) => { activeStorage.delete(k); },
  },
});
// Force HTTP/1.1 for every fetch in this test worker. On 10 November 2026, under CPU
// contention, Node's HTTP/2 client entered a native allocation loop when
// `DictationTransport` aborted unfinished chunk uploads on a shared session.
// About one run in twenty allocated ~140 MB/s, beyond test timeouts and
// teardown. One worker reached 23 GB and stopped the gate's own session.
// With HTTP/1.1 there were no failures in 80 runs.
//
// Only the test client changes. Browser fetch is exercised in WebKit by the
// device suite. Node does not export its bundled `Agent`, so use the matching
// undici major's latest release to satisfy `npm audit`. The global dispatcher
// also controls Node's bundled fetch. The test `fetch-protocol.test.ts` checks
// the negotiated protocol.
setGlobalDispatcher(new Agent({ allowH2: false }));

let fetchBase: PropertyDescriptor | null = null;
const fetchOwners: { active: boolean; wrapper: typeof fetch }[] = [];
function installBrowserFetch(origin: string): () => void {
  if (!fetchBase) fetchBase = Object.getOwnPropertyDescriptor(globalThis, 'fetch')!;
  const realFetch = fetchBase.value as typeof fetch;
  const owner = { active: true, wrapper: ((input: RequestInfo | URL, init?: RequestInit) => {
    if (typeof input === 'string') return realFetch(new URL(input, origin), init);
    return realFetch(input, init);
  }) as typeof fetch };
  fetchOwners.push(owner);
  Object.defineProperty(globalThis, 'fetch', { ...fetchBase, value: owner.wrapper });
  return () => {
    if (!owner.active) return;
    owner.active = false;
    let current: (typeof fetchOwners)[number] | undefined;
    for (let index = fetchOwners.length - 1; index >= 0; index -= 1) {
      const candidate = fetchOwners[index];
      if (candidate?.active) { current = candidate; break; }
    }
    if (current) Object.defineProperty(globalThis, 'fetch', { ...fetchBase!, value: current.wrapper });
    else {
      Object.defineProperty(globalThis, 'fetch', fetchBase!);
      fetchOwners.length = 0; fetchBase = null;
    }
  };
}

/** Register all phones for `story.ts` teardown. Some stories open two devices,
 * so `story()` drains this list in `finally` rather than disposing one phone. */
export const openPhones: Phone[] = [];

export class Phone {
  readonly root: HTMLElement;
  private keys: DeviceKeys | null = null;
  private cache = new TraceCache(512);
  private sockets: WebSocket[] = [];
  private disposed = false;
  // Retain the stop handle so teardown closes the app's internally created `Conn`.
  private app: { stop(): void } | null = null;
  // Capture the internal connection so `deliverRawFrame` exercises dispatch, gap
  // detection, caching and events instead of calling app internals directly.
  private conn: Conn | null = null;
  private readonly connEvents: ConnEvent[] = [];
  // The constructor wrapper captures this object. Capturing a boolean value
  // would not reflect subsequent changes to the outage flag.
  private readonly held = { down: false };
  private chatReceiptHold: { taken: (() => void) | null } | null = null;
  // Record registrations during startup because jsdom cannot list node listeners.
  private readonly documentListeners: { type: string; options: unknown }[] = [];

  /** The navigation records contain each URL and method because jsdom raises "Not implemented:
   * navigation". The story can inspect the app's remaining screen, while the
   * device suite checks actual navigation and the return to the folder.
   *
   * Keep `assign` and `replace` distinct: only `assign` preserves the current
   * history entry needed to return. Treating both identically would let a
   * mutation that removes the return route pass. */
  readonly navigations: { via: 'assign' | 'replace'; url: string }[] = [];

  private restoreAssign: (() => void) | null = null;
  private restoreFetch: (() => void) | null = null;

  /** Override the green "Deploy installed" duration before `open()`.
   * An absent override uses the app's constant. */
  installedVisibleMs: number | undefined = undefined;
  /** Lifetime of a green Stop line; the walkthrough default is long. */
  stopVisibleMs = 60_000;

  /** Assign another phone's storage map before `open()` to reproduce a device reload. */
  storage = new Map<string, string>();

  received(channel: string, type: string, requestId: string): number {
    return this.connEvents.filter((e) => e.kind === 'frame' && e.frame.channel === channel && e.frame.type === type
      && (e.frame.body as { request_id?: string } | null)?.request_id === requestId).length;
  }

  constructor(private readonly stack: Stack) {
    // Importing `app.ts` calls `main()`, which requires `#app`. Provide it
    // separately from the phone root so pairing startup cannot throw or be
    // mistaken for the phone's rendered screen.
    if (!document.getElementById('app')) {
      const appEl = document.createElement('div');
      appEl.id = 'app';
      document.body.appendChild(appEl);
    }
    this.root = document.createElement('div');
    this.root.id = 'phone';
    document.body.appendChild(this.root);
    openPhones.push(this);
  }

  /** Return after pairing and the app's first render. */
  async open(): Promise<void> {
    // Node fetch rejects relative URLs. Resolve against the stack's HTTPS
    // origin while retaining real fetch and capability routes.
    activeStorage = this.storage;
    this.restoreFetch = installBrowserFetch(this.stack.httpsUrl);
    this.keys = generateDeviceKeys();
    const pairConn = new Conn({ keys: this.keys, cache: this.cache, connect: () => wsTransport(this.stack.wsUrl) });
    const state = await pairConn.pair({
      token: this.stack.token(),
      server_pub_hex: this.stack.serverPubHex,
      ws_url: this.stack.wsUrl,
      wg_endpoint: '',
      wg_subnet_base: '10.7.0',
    });
    pairConn.dispose();
    const run = await this.prepare();
    try {
      await run(state);
    } finally {
      this.restoreOn?.();
    }
  }

  /** A null `sentAt` means the request has not been sent. */
  private readonly pairRequests: { sentAt: number | null; settled: boolean }[] = [];

  /** The counter tracks server-key fetches separately from code requests. A Safari tab makes neither. */
  serverKeyAsks = 0;
  pairRequestsMade(): number { return this.pairRequests.length; }

  // Report an unanswered request sent at or after `since` so a desk approval
  // can synchronize with the phone after its only outbound request.
  pairRequestWaitingSince(since: number): boolean {
    return this.pairRequests.some((r) => r.sentAt !== null && r.sentAt >= since && !r.settled);
  }

  /** Open the real pairing screen with the app startup dependencies. Code pairing
   * uses `/server-key` and `/ws` at the stack HTTPS origin and enters through
   * `run()`. Return after the pairing screen renders. With `standalone: false`,
   * render Safari's P0 screen instead. */
  async openUnpaired(opts: { standalone?: boolean } = {}): Promise<void> {
    activeStorage = this.storage;
    this.restoreFetch = installBrowserFetch(this.stack.httpsUrl);
    const keys = generateDeviceKeys();
    this.keys = keys;
    const run = await this.prepare();
    const { renderPairing } = await import('../../src/views/pairing.js');
    const { parseBundle, savePairedState } = await import('../../src/store.js');
    const wsHere = `${this.stack.httpsUrl.replace(/^https:/, 'wss:')}/ws`;
    let codeConn: Conn | null = null;
    let lastConn: Conn | null = null;
    const requests = this.pairRequests;
    this.pairing = renderPairing(this.root, {
      // Default to Home Screen mode. Safari P0 sends no requests and is tested
      // separately in `stories-setup.test.ts`.
      standalone: () => opts.standalone ?? true,
      fetchServerKey: async () => {
        this.serverKeyAsks++;
        const res = await fetch('/server-key', { cache: 'no-store' });
        if (res.status === 404) return 'old-server';
        if (!res.ok) throw new Error(`server key: HTTP ${res.status}`);
        return ((await res.json()) as { server_pub_hex: string }).server_pub_hex;
      },
      pairByCode: async (serverPubHex, code, onSent) => {
        codeConn?.dispose();
        const conn = new Conn({ keys, cache: this.cache, connect: () => wsTransport(wsHere) });
        codeConn = conn;
        const request = { sentAt: null as number | null, settled: false };
        requests.push(request);
        try {
          const paired = await conn.pairByCode(serverPubHex, wsHere, code, () => {
            request.sentAt = Date.now();
            onSent?.();
          });
          lastConn = conn;
          return paired;
        } catch (e) {
          conn.dispose();
          throw e;
        } finally {
          request.settled = true;
        }
      },
      pairByPaste: async (input, name) => {
        const bundle = parseBundle(input);
        const conn = new Conn({ keys, cache: this.cache, connect: () => wsTransport(bundle.ws_url) });
        try {
          const paired = await conn.pair(bundle, name);
          lastConn = conn;
          return paired;
        } catch (e) {
          conn.dispose();
          throw e;
        }
      },
      onPaired: async (paired) => {
        await savePairedState(paired);
        (lastConn as Conn | null)?.dispose();
        // Pairing succeeds through Node's TLS socket, but the document's socket
        // did not connect to the stack's `wss://` listener. Start the app on the
        // plain listener used by other stories, retaining the paired identity.
        try {
          await run({ ...paired, wsUrl: this.stack.wsUrl });
        } finally {
          this.restoreOn?.();
        }
      },
      abandon: () => { codeConn?.dispose(); codeConn = null; },
    });
  }

  private pairing: { stop(): void } | null = null;
  private restoreOn: (() => void) | null = null;

  /** Install connection and socket capture, navigation recording and listener
   * recording before starting the app.
   * The `restoreOn` callback reverses connection and listener interception after
   * startup, or at disposal if startup never completes. */
  private async prepare(): Promise<(state: Awaited<ReturnType<Conn['pair']>>) => Promise<void>> {
    // Capture sockets opened during startup and reconnects. Disposal closes
    // each finished story's `Conn`, preventing a delayed reconnect from being
    // captured by a later phone. Within a two-phone story both phones must use
    // the same stack: the currently installed wrapper captures either phone's
    // sockets without filtering the URL.
    const sockets = this.sockets;
    const held = this.held;
    (globalThis as { WebSocket: typeof WebSocket }).WebSocket = class extends RealWebSocket {
      constructor(url: string | URL, protocols?: string | string[]) {
        super(url, protocols);
        sockets.push(this as unknown as WebSocket);
        // Close each replacement socket to sustain the outage. A single close
        // allows the app to reconnect after half a second, leaving no interval
        // for the resident output whose loss the story tests.
        if (held.down) this.addEventListener('open', () => this.close());
        // An unhandled Node socket error is an uncaught exception. Teardown can
        // reset a pending upgrade and fail an unrelated story. Absorb the event
        // here because `Conn` already reconnects, and link-loss stories assert
        // on app behavior rather than this event.
        this.addEventListener('error', () => {});
      }
    } as unknown as typeof WebSocket;
    // Capture `Conn` by wrapping `on`, which `run()` calls once after
    // construction. The returned stop handle does not expose the instance
    // needed by `deliverRawFrame`.
    const originalOn = Conn.prototype.on;
    const phone = this;
    Conn.prototype.on = function (this: Conn, cb: Parameters<Conn['on']>[0]): void {
      phone.conn = this;
      originalOn.call(this, (event) => {
        phone.connEvents.push(event);
        const hold = phone.chatReceiptHold;
        if (hold && !hold.taken && event.kind === 'frame'
          && event.frame.channel === 'control' && event.frame.type === 'chat_ack') {
          hold.taken = () => cb(event);
          return;
        }
        cb(event);
      });
    };
    // Install before `run()` so responses navigate through this recorder.
    const navsHere = this.navigations;
    const phoneRef = this;
    // Replace the whole location with a plain object. In jsdom,
    // `Location.assign` is non-configurable and non-writable. Redefinition
    // fails, and a proxy returning a replacement violates its invariant.
    // Copy the fields the app reads and supply recording methods.
    const realLocation = window.location;
    const stand = {
      href: realLocation.href,
      origin: realLocation.origin,
      protocol: realLocation.protocol,
      host: realLocation.host,
      hostname: realLocation.hostname,
      port: realLocation.port,
      pathname: realLocation.pathname,
      search: realLocation.search,
      hash: realLocation.hash,
      toString: () => realLocation.href,
      replace: (u: string) => { navsHere.push({ via: 'replace', url: u }); },
      reload: () => {},
      assign: (u: string) => {
        navsHere.push({ via: 'assign', url: u });
      },
    };
    Object.defineProperty(window, 'location', { configurable: true, value: stand });
    this.restoreAssign = () => {
      Object.defineProperty(window, 'location', { configurable: true, value: realLocation });
    };

    const seen = this.documentListeners;
    const originalAdd = document.addEventListener.bind(document);
    document.addEventListener = ((type: string, cb: EventListenerOrEventListenerObject, options?: unknown) => {
      seen.push({ type, options });
      return originalAdd(type as keyof DocumentEventMap, cb as EventListener, options as AddEventListenerOptions | boolean | undefined);
    }) as typeof document.addEventListener;
    this.restoreOn = () => {
      Conn.prototype.on = originalOn;
      document.addEventListener = originalAdd as typeof document.addEventListener;
      this.restoreOn = null;
    };
    // Importing `app.ts` starts pairing in `#app`. In jsdom, absent
    // `display-mode` yields P0 with no request. If startup detects standalone
    // mode, it can fetch `/server-key` and repeatedly dial `/ws`. Leave that
    // startup fetch unanswered to prevent background pairing. A run without
    // this guard logged no stray request, possibly because Node rejected the
    // private certificate and left the pairing screen retrying in the
    // background. That observation does not guarantee isolation.
    let app: typeof import('../../src/app.js');
    try {
      const quiet = globalThis.fetch;
      globalThis.fetch = ((input: RequestInfo | URL, init?: RequestInit) =>
        (input === '/server-key' ? new Promise<Response>(() => {}) : quiet(input, init))) as typeof fetch;
      try {
        app = await import('../../src/app.js');
        await app.initialStartup;
      } finally {
        globalThis.fetch = quiet;
      }
    } catch (e) {
      this.restoreOn();
      throw e;
    }
    const { run } = app;
    const keys = this.keys!;
    return async (state) => {
      // The editor module from source: the built `/editor.js` is not served
      // to this document.
      const loadEditor = () => import('../../src/editor/editor.js');
      this.app = await run(state, keys, this.cache, this.root,
        { loadEditor,
          ...(this.installedVisibleMs !== undefined ? { installedVisibleMs: this.installedVisibleMs } : {}),
          stopVisibleMs: this.stopVisibleMs });
    };
  }

  listenersOnDocument(): { type: string; options: unknown }[] {
    return this.documentListeners;
  }

  /** The helper counts sockets that are not closed, including connecting and closing ones,
   * so teardown checks detect active sockets. Only walkthrough sockets use
   * this document. */
  openSocketCount(): number {
    return this.sockets.filter((s) => s.readyState !== WebSocket.CLOSED).length;
  }

  appStarted(): boolean { return this.app !== null; }

  connectionState(): 'connecting' | 'live' | 'reconnecting' | 'unpaired' | undefined {
    return this.connEvents.filter((event): event is Extract<ConnEvent, { kind: 'status' }> =>
      event.kind === 'status').at(-1)?.state;
  }

  connectionTransitions(state: 'connecting' | 'live' | 'reconnecting' | 'unpaired'): number {
    return this.connEvents.filter((event) => event.kind === 'status' && event.state === state).length;
  }

  /** Distinguish a transient admission refusal from an ASR or product failure.
   * The visible sentence deliberately omits protocol terms. */
  dictationFailures(): Extract<ConnEvent, { kind: 'dictation-failed' }>[] {
    return this.connEvents.filter(
      (event): event is Extract<ConnEvent, { kind: 'dictation-failed' }> =>
        event.kind === 'dictation-failed',
    );
  }

  /** Stop the connection as well as sockets. Stopping only the server leaves
   * backoff reconnects active for the test process's lifetime. Disposal is
   * idempotent because a story and `story()`'s `finally` can both call it. */
  dispose(): void {
    if (this.disposed) return;
    this.disposed = true;
    this.pairing?.stop();
    this.restoreOn?.();
    this.app?.stop();
    for (const s of this.sockets) s.close();
    // Restore navigation recording so a later phone cannot append to this
    // phone's navigation array.
    this.restoreAssign?.();
    this.restoreAssign = null;
    this.restoreFetch?.();
    this.restoreFetch = null;
    // Remove the screen so later document-wide queries cannot match it.
    this.root.remove();
  }

  /** Replace decryption while retaining real dispatch, gap detection, caching
   * and the `frame` event. Session keys remain internal to `Conn`. This lets
   * stories inject malformed frames to reproduce version skew: the server
   * otherwise cannot send shapes excluded by its own types. */
  deliverRawFrame(msg: unknown): void {
    if (!this.conn) throw new Error('no connection open yet');
    // eslint-disable-next-line @typescript-eslint/no-explicit-any
    const anyConn = this.conn as any;
    const session = anyConn.session as { decrypt(b: Uint8Array): Uint8Array };
    const originalDecrypt = session.decrypt.bind(session);
    session.decrypt = () => new TextEncoder().encode(JSON.stringify(msg));
    try {
      anyConn.onTransport(new Uint8Array(0));
    } finally {
      session.decrypt = originalDecrypt;
    }
  }

  /** Send a frame through this device's real enrolled connection when the app
   * will not compose it. For example, alert state is keyed by the sending
   * device and cannot be tested through a second enrolment. This reproduces
   * a malformed frame from an older app build without changing the running app.
   *
   * Use visible controls for actions they support. Calling the connection for
   * those actions would bypass the screen the story is meant to test. */
  asThisDevice(f: (conn: Conn) => void): void {
    if (!this.conn) throw new Error('no connection open yet');
    f(this.conn);
  }

  /** Withhold the next `chat_ack` on `control` from app dispatch after the real
   * connection receives it. Other events and the app's real deadline remain
   * active. The `release()` callback delivers that receipt late, or ends the
   * hold if the receipt has not arrived. */
  withholdChatReceipt(): { release(): void } {
    if (this.chatReceiptHold) throw new Error('a chat receipt is already being withheld');
    const hold: { taken: (() => void) | null } = { taken: null };
    this.chatReceiptHold = hold;
    return {
      release: () => {
        if (this.chatReceiptHold !== hold) return;
        this.chatReceiptHold = null;
        hold.taken?.();
      },
    };
  }

  /** The helper returns the next cached sequence for injected frames. A jump would add a gap
   * to `Conn`'s tracking state even if app validation rejects the frame. */
  nextSeq(channel: string): number {
    return this.cache.lastSeq(channel) + 1;
  }

  /** Close the socket to exercise the transport's `onClose` callback. It passes
   * no close reason to `Conn`, so a clean close and a detected cellular drop
   * follow the same reconnect path. Only `Conn.scheduleReconnect` restores
   * the connection.
   * Stories can then test a confirmation sheet open at link loss. */
  dropLink(): void {
    const ws = this.sockets.at(-1);
    if (!ws) throw new Error('no socket has been opened yet');
    ws.close();
  }

  takeLinkDown(): void {
    this.held.down = true;
    this.dropLink();
  }

  restoreLink(): void { this.held.down = false; }

  /** Close reconnects throughout the requested outage. Return when the outage
   * ends, without waiting for the app's reconnect backoff. */
  async holdLinkDown(ms: number): Promise<void> {
    this.takeLinkDown();
    try {
      await testWindow(ms, 'the outage is the length the story asked for');
    } finally {
      this.restoreLink();
    }
  }

  screen(): string {
    return this.root.textContent ?? '';
  }

  /** The helper exposes cached frames for checking server outcomes that the UI deliberately
   * summarizes conservatively. Screen assertions remain separate. */
  frames(channel: string) {
    return this.cache.frames(channel);
  }

  /** Put `body` in place of the cached record at `seq`, as a build that
   * could not join a record's parts left it in the cache. The current
   * server joins every record, so a story cannot get the note from it.
   * Rebuilt through the cache's public operations, in sequence order. */
  holdInCache(channel: string, seq: number, body: unknown): void {
    const held = this.cache.frames(channel);
    if (!held.some((f) => f.seq === seq)) throw new Error(`the cache holds no record ${seq} on ${channel}`);
    this.cache.reset(channel);
    for (const f of held) this.cache.append(f.seq === seq ? { ...f, body } : f);
  }

  /** The helper counts requests across reconnect cache resets to distinguish a fresh
   * finished-row request from a cached row that remains renderable. */
  finishedRequestCount(kind: 'list' | 'ids'): number {
    return this.connEvents.filter((event) => event.kind === 'finished-children-started'
      && event.request.kind === kind).length;
  }

  forgetOutcome(id: string): string | undefined {
    const event = [...this.connEvents].reverse().find((e) => e.kind === 'forget' && e.modelId === id);
    return event?.kind === 'forget' ? event.result ?? event.state : undefined;
  }

  /** Follow one parent's refresh from the first changed snapshot or lookup
   * through the list reply. The two phones may receive the change in either order. */
  watchFinishedRemoval(parentId: string, topId: string) {
    const start = this.connEvents.length;
    const before = this.activityRow(topId)?.finished_generation;
    if (typeof before !== 'string') throw new Error('missing initial finished generation');
    return () => {
      const current = this.activityRow(topId)?.finished_generation;
      const lists = new Set<string>();
      const trace: string[] = [];
      let observed = false;
      let complete = false;
      for (const event of this.connEvents.slice(start)) {
        if (event.kind === 'frame' && event.frame.type === 'models') {
          const body = event.frame.body as { models?: Record<string, unknown>[] };
          const generation = body.models?.find((row) => row.id === topId)?.finished_generation;
          if (generation === current && generation !== before) observed = true;
          trace.push('map ' + generation);
        } else if (event.kind === 'finished-children-started') {
          const r = event.request;
          trace.push([r.kind, r.topId, r.kind === 'list' && r.parentId, event.nonce].join(' '));
          if (observed && r.kind === 'list' && r.parentId === parentId
            && r.topId === topId && r.after === undefined) lists.add(event.nonce);
        } else if (event.kind === 'finished-children') {
          const a = event.answer;
          trace.push([a.nonce, a.finished_generation, 'rows' in a ? a.total : 'ids'].join(' '));
          if (a.finished_generation !== current || current === before) continue;
          if ('entries' in a) {
            if (a.entries.some((entry) => entry.id === parentId && 'row' in entry)) observed = true;
          } else if (lists.has(a.nonce) && a.total === 0 && a.rows.length === 0) complete = true;
        }
      }
      return { complete, before, current, events: trace.slice(-12) };
    };
  }

  /** Compare authoritative activity with the rendered shell. A live interaction
   * mode does not distinguish server states `Starting` and `Running`. */
  activityState(modelId: string): string | undefined {
    const state = this.activityRow(modelId)?.state;
    return typeof state === 'string' ? state : undefined;
  }

  /** Compare snapshot sequences to establish that publication follows the
   * control event under test. */
  latestModelsSequence(): number {
    return this.cache.frames('control')
      .filter((frame) => frame.type === 'models')
      .reduce((max, frame) => Math.max(max, frame.seq), 0);
  }

  private activityRows(): Record<string, unknown>[] {
    const snapshot = this.cache.frames('control').filter((frame) => frame.type === 'models').at(-1);
    const body = snapshot?.body;
    if (!body || typeof body !== 'object' || !('models' in body)) return [];
    const models = (body as { models?: unknown }).models;
    return Array.isArray(models)
      ? models.filter((row): row is Record<string, unknown> => row !== null && typeof row === 'object')
      : [];
  }

  /** The resident's row as the server last published it, before the app parses it. */
  activityRow(modelId: string): Record<string, unknown> | undefined {
    return this.activityRows().find((row) => row.id === modelId);
  }

  private elementById(selector: string, attribute: string, value: string): HTMLElement | null {
    return Array.from(this.root.querySelectorAll(selector))
      .find((element) => element.getAttribute(attribute) === value) as HTMLElement | undefined ?? null;
  }

  private residentButton(modelId: string): HTMLElement | null {
    return this.elementById('[data-resident-open]', 'data-resident-open', modelId);
  }

  private residentEntry(modelId: string): HTMLElement | null {
    const button = this.residentButton(modelId);
    return button?.closest('[data-resident]') as HTMLElement | null ?? button;
  }

  private workspaceCardFor(modelId: string): HTMLElement | null {
    const workspaceId = this.activityRow(modelId)?.workspace_id;
    if (typeof workspaceId !== 'string') return null;
    return this.elementById('[data-workspace]', 'data-workspace', workspaceId);
  }

  private revealResident(modelId: string): HTMLElement | null {
    return this.residentButton(modelId);
  }

  openResident(modelId: string): void {
    const button = this.revealResident(modelId);
    if (!button) throw new Error(`no visible resident entry for ${modelId}; the screen reads: ${this.screen().slice(0, 400)}`);
    if ((button as HTMLButtonElement).disabled) throw new Error(`resident ${modelId} cannot be opened right now`);
    button.click();
  }

  private legacyResidentQuery(selector: string): { handled: false } | { handled: true; value: HTMLElement | null } {
    // Resolve the tests' flat-list `[data-model]` selectors to workspace
    // elements without adding compatibility markup to the app.
    const match = selector.match(/^\[data-model="([^"]+)"\](.*)$/);
    if (!match) return { handled: false };
    const [, modelId, rawSuffix] = match;
    const suffix = rawSuffix!.trim();
    const entry = this.residentEntry(modelId!);
    const row = this.activityRow(modelId!);

    if (suffix === '') return { handled: true, value: entry ?? this.workspaceCardFor(modelId!) };
    if (suffix === '.rowhit') {
      return {
        handled: true,
        value: this.residentButton(modelId!),
      };
    }

    const stateMatch = suffix.match(/^\[data-state="([^"]+)"\]$/);
    if (stateMatch) {
      // Translate wire states such as "handed-off" to displayed text such
      // as "Handed off" before matching metadata.
      const metadata = entry?.querySelector('.resident-meta') as HTMLElement | null;
      const word = stateWord(stateMatch[1]!).toLowerCase();
      return {
        handled: true,
        value: metadata?.textContent?.toLowerCase().includes(word) ? metadata : null,
      };
    }
    const harnessMatch = suffix.match(/^\[data-harness\]$/);
    if (harnessMatch) {
      const metadata = entry?.querySelector('.resident-meta') as HTMLElement | null;
      const expected = row?.harness === 'codex' ? 'codex' : 'claude code';
      return { handled: true, value: metadata?.textContent?.toLowerCase().includes(expected) ? metadata : null };
    }
    const pendingMatch = suffix.match(/^\[data-pending-approvals(?:="(\d+)")?\]$/);
    if (pendingMatch) {
      const pending = row?.pending_approvals;
      const matches = typeof pending === 'number' && pending > 0
        && (pendingMatch[1] === undefined || pending === Number(pendingMatch[1]));
      return { handled: true, value: matches ? entry : null };
    }
    return { handled: true, value: entry?.querySelector(suffix) as HTMLElement | null ?? null };
  }

  $(selector: string): HTMLElement | null {
    const legacy = this.legacyResidentQuery(selector);
    if (legacy.handled) return legacy.value;
    return this.root.querySelector(selector);
  }

  all(selector: string): HTMLElement[] {
    return Array.from(this.root.querySelectorAll(selector));
  }

  /** Fail at the attempted action when a control is absent or disabled.
   * Continuing would misreport the failure at a later story step. */
  tap(selector: string): void {
    const legacy = selector.match(/^\[data-model="([^"]+)"\](.*)$/);
    if (legacy) {
      const modelId = legacy[1]!;
      const suffix = legacy[2]!.trim();
      const button = this.revealResident(modelId);
      const el = suffix === '.rowhit' ? button : button?.closest('[data-resident]')?.querySelector(suffix) as HTMLElement | null;
      if (!el) throw new Error(`nothing to tap for resident ${modelId} at ${selector}; the screen reads: ${this.screen().slice(0, 400)}`);
      if ((el as HTMLButtonElement).disabled) throw new Error(`the control at ${selector} is disabled`);
      el.click();
      return;
    }
    const el = this.$(selector);
    if (!el) throw new Error(`nothing to tap at ${selector}; the screen reads: ${this.screen().slice(0, 400)}`);
    if ((el as HTMLButtonElement).disabled) throw new Error(`the control at ${selector} is disabled`);
    el.click();
  }

  /** Keep sliding separate from clicking: a tap must not trigger Send or Stop.
   * Combining the helpers would prevent stories from detecting that failure. */
  slide(selector: string): void {
    const el = this.$(selector);
    if (!el) throw new Error(`nothing to slide at ${selector}; the screen reads: ${this.screen().slice(0, 400)}`);
    if (el.getAttribute('aria-disabled') === 'true') throw new Error(`the control at ${selector} is disabled`);
    slideTrack(el);
  }

  /** Send a pointer press and release without movement to reproduce an
   * accidental touch. A bare click does not exercise that gesture. */
  brush(selector: string): void {
    const el = this.$(selector);
    if (!el) throw new Error(`nothing to brush at ${selector}; the screen reads: ${this.screen().slice(0, 400)}`);
    brushTrack(el);
  }

  /** Dispatch `input` as well as setting the value because controls use that
   * event to update their enabled state. */
  typeInto(selector: string, text: string): void {
    const el = this.$(selector) as HTMLInputElement | null;
    if (!el) throw new Error(`no field at ${selector}`);
    el.value = text;
    el.dispatchEvent(new Event('input', { bubbles: true }));
  }

  /** Wait for no new `models` frame on `control` for `quietMs`. Resident startup
   * can publish several maps as `last_activity` changes, measured at 71 ms and
   * 134 ms after the initial row in this suite's trace store. Each valid map
   * clears the frame-error flag. Injecting an error before this burst ends can
   * therefore hide its banner before a coalesced redraw under CPU load.
   * Track the highest sequence across polls so cache eviction cannot reduce it. */
  async activityMapSettled(quietMs = 600, timeoutMs = 10000): Promise<void> {
    let seenUpTo = 0;
    let changedAt = Date.now();
    await this.until(`the activity map has been quiet for ${quietMs}ms`, () => {
      const newest = this.cache.frames('control')
        .filter((f) => f.type === 'models')
        .reduce((max, f) => Math.max(max, f.seq), 0);
      if (newest > seenUpTo) { seenUpTo = newest; changedAt = Date.now(); }
      return seenUpTo > 0 && Date.now() - changedAt >= quietMs;
    }, timeoutMs);
  }

  /** Wait for `running` in the activity map before the first chat to a fresh
   * resident. The helper `stack.startResident` returns the launch ID before
   * shim registration. Chat without a shim is refused as "session not
   * connected", with no queue or retry. The state becomes `running` after
   * harness output on a post-launch registered connection, establishing shim
   * readiness independently of which screen is open. */
  async untilTakesMessages(modelId: string): Promise<void> {
    await this.until(
      `${modelId} is running and can take a message`,
      () => this.activityState(modelId) === 'running',
      RESIDENT_START_WAIT_MS,
    );
  }

  /** Append the screen text read after a failed wait so diagnostics describe
   * the final rendered state. */
  async until(what: string, f: () => unknown, timeoutMs?: number): Promise<void> {
    try {
      await until(what, () => Boolean(f()), timeoutMs);
    } catch (e) {
      throw new Error(`${(e as Error).message}\nthe screen reads: ${this.screen().slice(0, 600)}`);
    }
  }
}
