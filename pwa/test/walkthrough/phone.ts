// The phone half of the walkthrough: the real app, mounted in a document, with
// a real Noise session to a real server.
//
// `run()` is the app's own entry point — the same function `main()` calls once
// pairing is done — so a story exercises the routing, the connection, the
// caching and the views together, in the order a person meets them. The unit
// tests call the view functions directly with hand-made arguments; that is what
// let four separate controls ship present, wired, and inert.
import 'fake-indexeddb/auto';
import { Agent, setGlobalDispatcher } from 'undici';
import { Conn, type ConnEvent } from '../../src/conn.js';
import { generateDeviceKeys, type DeviceKeys } from '../../src/identity.js';
import { TraceCache } from '../../src/cache.js';
import { wsTransport } from '../integration/ws-transport.js';
import { slide as slideTrack, tapKnob as brushTrack } from '../gesture.js';
import { stateWord } from '../../src/views/parts.js';
import { until, type Stack } from './server.js';
import { testWindow } from '../helpers/test-window.js';

// The app builds its own transport from the document's `WebSocket`, and that
// is the one to leave in place. Substituting Node's — the obvious move, since
// the pairing helper next door uses it — silently breaks the app's transport:
// it accepts a message only `if (ev.data instanceof ArrayBuffer)`, and a Node
// socket hands back a Node ArrayBuffer, which is a different intrinsic from the
// document's. Nothing throws. Every frame is simply dropped, and the connection
// hangs at the handshake with no error anywhere.
//
// `dropLink()` needs a handle on that same socket, and `run()` never hands its
// `Conn` back to the caller — it is built and owned entirely inside the
// function under test. So the document's own `WebSocket` constructor is
// wrapped to remember every socket it creates, which is the only seam the app
// exposes. This is not a fake transport; every socket the wrapper hands back
// is a real one, still doing real jsdom-over-loopback I/O — the wrapper only
// keeps a reference to the side.
const RealWebSocket = globalThis.WebSocket;
// This runtime leaves `localStorage` undefined inside the jsdom document, so
// a phone has none to keep the app's remembered ids in. The global stands in
// for the storage of whichever `Phone` opened last (`open()` points it at that
// phone's own `storage`), so two phones are two devices unless a story hands
// one the other's map, which is a reload of the same device. Only one phone at
// a time should be live in a story that depends on this.
let activeStorage = new Map<string, string>();
if (typeof (globalThis as { localStorage?: unknown }).localStorage === 'undefined') {
  (globalThis as { localStorage: Pick<Storage, 'getItem' | 'setItem' | 'removeItem'> }).localStorage = {
    getItem: (k) => activeStorage.get(k) ?? null,
    setItem: (k, v) => { activeStorage.set(k, String(v)); },
    removeItem: (k) => { activeStorage.delete(k); },
  };
}
// Every fetch the app makes in a story goes over HTTP/1.1, never HTTP/2.
//
// The app runs here on Node's own fetch, which offers `h2` and gets it from the
// stack's `tunneld`. When dictation settles, `DictationTransport` aborts the
// chunk uploads still in flight; over HTTP/2 those are streams on one shared
// session, and about one run in twenty under CPU contention left the worker's
// main thread in a native loop allocating ~140 MB/s, unreachable by any test
// timeout or teardown. One such worker reached 23 GB and took the session
// running the gate down with it. Forced to HTTP/1.1: none in 80 runs.
//
// The app is unchanged: on a phone those requests go through the browser's
// fetch, a different implementation, and the device layer covers that path in
// real WebKit. This is the test process's client only. Node does not export
// its bundled `Agent`, hence `undici` as a devDependency at the major Node
// bundles (the newest release of it, since earlier ones carry advisories
// `npm audit` refuses); `setGlobalDispatcher` writes the global Node's own
// fetch reads.
// Process-wide, which is the point: no fetch in a walkthrough worker may take
// the HTTP/2 path. `fetch-protocol.test.ts` pins the negotiated protocol.
setGlobalDispatcher(new Agent({ allowH2: false }));

/** How long `untilTakesMessages` gives a resident to start. Start-up was
 *  measured from 77 ms to 1.6 s on a loaded machine; the margin is for a
 *  heavier one, and a wait that runs out is a resident that never spoke. */
const RESIDENT_START_WAIT_MS = 30_000;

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

/** Every `Phone` this process has constructed, so `story()` (in
 *  `story.ts`) can dispose all of them without assuming one phone per
 *  story — at least one story opens two, each with its own identity, and
 *  both need to go. `story()` drains this list in its `finally` rather than
 *  holding a single phone reference. */
export const openPhones: Phone[] = [];

export class Phone {
  readonly root: HTMLElement;
  private keys: DeviceKeys | null = null;
  private cache = new TraceCache(512);
  private sockets: WebSocket[] = [];
  private disposed = false;
  // The handle `run()` returns, captured so `dispose()` can close the `Conn`
  // it owns and never otherwise hands back.
  private app: { stop(): void } | null = null;
  // The `Conn` instance `run()` builds internally and never hands back —
  // captured the same way `dropLink()` gets at the socket, by wrapping the
  // one seam the app exposes. `deliverRawFrame` below needs it to drive a
  // frame through the real dispatch pipeline (decrypt, gap detection, cache,
  // emit) rather than by calling `app.ts`'s internals directly, which would
  // prove nothing about the connection this app actually runs on.
  private conn: Conn | null = null;
  private readonly connEvents: ConnEvent[] = [];
  // Read by the WebSocket wrapper installed in `open()`. An object rather than
  // a boolean field because that wrapper is a class expression that captures
  // by value at construction time; a captured `false` would never see the flag
  // turn true.
  private readonly held = { down: false };
  // Set by `withholdChatReceipt`: the one receipt being kept from the app, and
  // how to hand it over once it has arrived.
  private chatReceiptHold: { taken: (() => void) | null } | null = null;
  // Every `document.addEventListener` the app makes while starting up. jsdom
  // exposes no way to ask a node what is listening on it, so the registrations
  // are recorded as they happen.
  private readonly documentListeners: { type: string; options: unknown }[] = [];

  /** Every in-view navigation the app asked this document to make, in order,
   *  **and by which call**.
   *
   *  jsdom implements none — it raises "Not implemented: navigation" — so
   *  without this the app's PDF hand-off is exercised by nothing at all here.
   *
   *  A stand-in for the engine, and deliberately a thin one: it records where
   *  the app tried to send this view and stops there, so the story can go on
   *  inspecting the screen the app left behind. What a real engine does with
   *  that navigation, and whether the way back lands on the folder again, is
   *  the device layer's question and is asked there against real WebKit.
   *
   *  **`assign` and `replace` are recorded apart, and that is the point.** They
   *  differ in exactly one way — whether the entry the app is sitting on
   *  survives — and that entry is the whole of the way back. A stand-in that
   *  answered both the same would let the one mutation that destroys the
   *  feature pass every story in this file. */
  readonly navigations: { via: 'assign' | 'replace'; url: string }[] = [];

  /** Makes the stand-in refuse, the way an engine that will not navigate does.
   *  That is the branch the preview screen's one-control fallback exists for. */
  refuseNavigation = false;

  private restoreAssign: (() => void) | null = null;
  private restoreFetch: (() => void) | null = null;

  /** How long the app keeps a green "Update installed" line up. Set before
   *  `open()`; absent means the app's own constant. */
  installedVisibleMs: number | undefined = undefined;

  /** This device's `localStorage`. Assign another phone's map before `open()`
   *  to model the same device reloading. */
  storage = new Map<string, string>();

  /** How many frames of this type the connection has delivered on `channel`
   *  whose body names `requestId`. */
  received(channel: string, type: string, requestId: string): number {
    return this.connEvents.filter((e) => e.kind === 'frame' && e.frame.channel === channel && e.frame.type === type
      && (e.frame.body as { request_id?: string } | null)?.request_id === requestId).length;
  }

  constructor(private readonly stack: Stack) {
    // `app.ts` runs `main()` on import, and `main()` reaches for `#app`.
    // Giving it one keeps that unrelated code path from throwing into the
    // story; the phone's own screen is a separate element, so nothing the
    // pairing intake renders is ever mistaken for what the app is showing.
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

  /** Pairs and opens the app, which is what the operator's phone does the
   *  first time. Returns once the app has rendered its first screen. */
  async open(): Promise<void> {
    // jsdom supplies Node's fetch, whose URL parser rejects browser-relative
    // paths. Resolve them exactly as a page at this stack's HTTPS origin
    // would, while retaining the real fetch and real capability route.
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

  /** Every code request the pairing screen has made, in order: when it went
   *  to the server (`sentAt`, null until then) and whether it has settled. */
  private readonly pairRequests: { sentAt: number | null; settled: boolean }[] = [];

  /** Whether a code request that went to the server at or after `since` is
   *  still waiting for an answer, which is what the computer's approval
   *  needs to find. The phone sends nothing more once it has asked, so this
   *  is read on the phone's side. */
  /** How many times the pairing screen asked for `/server-key`, and how many
   *  code requests it made. A Safari tab makes neither. */
  serverKeyAsks = 0;
  pairRequestsMade(): number { return this.pairRequests.length; }

  pairRequestWaitingSince(since: number): boolean {
    return this.pairRequests.some((r) => r.sentAt !== null && r.sentAt >= since && !r.settled);
  }

  /** Opens the app on a device that has never paired, the way it is opened
   *  from the Home Screen the first time: the pairing screen, drawn by the
   *  app's own `renderPairing` with the dependencies `app.ts`'s startup gives
   *  it. The code request goes to the stack's real `/server-key` and `/ws` at
   *  its HTTPS origin, as `wsUrlHere()` does on a phone, and a pairing enters
   *  the app through `run()`. Returns once the pairing screen is up.
   *
   *  `standalone: false` opens it as a Safari tab instead, which draws P0. */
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
      // The seam that makes this document count as the app opened from the
      // Home Screen. A tab gets P0 and sends nothing, which no story here is
      // about; `stories-setup` checks that screen on its own.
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
        // The app's own socket is the document's `WebSocket`, and over the
        // stack's `wss://` origin it never came up in this document (the
        // pairing itself, on Node's socket, did). So the app is entered on
        // the plain listener every other story's phone uses. The pairing that
        // produced `paired` is untouched; only where the app dials next is.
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

  /** Everything `run()` needs around it in this document: the socket
   *  wrapper, the captured `Conn`, the stand-in `location`, the recorded
   *  document listeners, and the app module itself. Answers with the call
   *  that starts the app for a pairing. `restoreOn` undoes the `Conn` capture
   *  and the listener recording once the app has started, or at `dispose()`
   *  when it never did. */
  private async prepare(): Promise<(state: Awaited<ReturnType<Conn['pair']>>) => Promise<void>> {
    // Installed once per phone, right before `run()` is the one thing that
    // calls `new WebSocket(...)` on the document's global — after this point,
    // every socket the app opens for *this* phone's own stack (the resume
    // connection, and every reconnect after a drop) lands in `this.sockets`.
    //
    // No longer filtered by URL. The filter existed because a story could
    // finish while its `Conn` was still retrying its own dead server on an
    // exponential backoff, and that stray reconnect's `new WebSocket()` could
    // land in a later phone's array — `dropLink()` would then close a socket
    // nobody was using while the real one stayed up. `dispose()` below closes
    // every phone's `Conn` deterministically at the end of its story (see
    // `story()` in `story.ts`), so no reconnect from a finished story
    // survives to be mistaken for a live one, and the filter has nothing left
    // to guard against. Capturing unconditionally is only safe within a
    // two-phone story because both phones dial the same stack: whichever
    // phone's wrapper is currently installed as `globalThis.WebSocket`
    // captures every socket opened through it regardless of which phone's
    // `Conn` triggered it, but either way it is a real socket belonging to
    // this story's stack.
    const sockets = this.sockets;
    const held = this.held;
    (globalThis as { WebSocket: typeof WebSocket }).WebSocket = class extends RealWebSocket {
      constructor(url: string | URL, protocols?: string | string[]) {
        super(url, protocols);
        sockets.push(this as unknown as WebSocket);
        // An outage that lasts, rather than the single drop `dropLink` gives.
        // The app reconnects in half a second, so a story that only closes the
        // socket once has no window a resident could speak into; closing each
        // replacement as it opens is what a cellular dead spot does, and it is
        // the condition the loss under test needs.
        if (held.down) this.addEventListener('open', () => this.close());
        // A socket whose `error` event has no listener is an *uncaught
        // exception* in Node, not a rejected promise — so a connection reset
        // while a stack is being torn down takes the whole run down with it,
        // reported against whichever file happened to be running. That is
        // exactly what teardown looks like from the client side: the server
        // goes away mid-upgrade and the pending HTTP request is reset.
        //
        // Swallowed rather than logged, and only here: the app's own `Conn`
        // already treats a dropped socket as a reconnect, and every story that
        // is *about* losing the link asserts on what the app did, never on
        // this event. Nothing reads it, so nothing is hidden by absorbing it.
        this.addEventListener('error', () => {});
      }
    } as unknown as typeof WebSocket;
    // `run()` builds its own `Conn` and hands back only a `stop()` handle, not
    // the instance itself, so `deliverRawFrame` needs it captured a different
    // way: wrapping `on`, which `run()` calls exactly once, right after
    // construction, to install its own dispatcher.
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
    // Installed before `run()`, because the app captures nothing here — it
    // navigates the document's own view when the answer arrives.
    const navsHere = this.navigations;
    const phoneRef = this;
    // The whole `location` is replaced on the window, and with a **plain
    // object** rather than a proxy over the real one. jsdom declares
    // `Location.assign` non-configurable and non-writable, which defeats both
    // redefining it in place and proxying it: a proxy is required to hand back
    // the real value of such a property, so the interception is thrown out as
    // an invariant violation. Copying the fields anything here reads and
    // supplying our own `assign` sidesteps that entirely.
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
        if (phoneRef.refuseNavigation) throw new Error('this engine will not navigate');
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
    // Importing app.ts runs its own startup, which finds no pairing in this
    // document's storage and draws the pairing screen into `#app`. jsdom has
    // no `display-mode`, so that screen is P0 and asks nothing; were it ever
    // to count as standalone it would ask for `/server-key` and, given one,
    // dial `/ws` to pair by code, retrying for as long as the page lives. Its key request is left
    // unanswered, so that screen never dials. A precaution: one stories file
    // run without it showed no stray request in the server's log, most
    // likely because Node's fetch refuses the stack's private certificate,
    // which leaves the screen retrying in the background instead.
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
      this.app = await run(state, keys, this.cache, this.root,
        this.installedVisibleMs === undefined ? {} : { installedVisibleMs: this.installedVisibleMs });
    };
  }

  /** What the app registered on `document` while starting up. */
  listenersOnDocument(): { type: string; options: unknown }[] {
    return this.documentListeners;
  }

  /** Every socket this phone's document has opened, so a story can prove it
   *  left none behind. The walkthrough's own sockets are the only ones on
   *  this document. */
  openSocketCount(): number {
    return this.sockets.filter((s) => s.readyState !== WebSocket.CLOSED).length;
  }

  connectionState(): 'connecting' | 'live' | 'reconnecting' | 'unpaired' | undefined {
    return this.connEvents.filter((event): event is Extract<ConnEvent, { kind: 'status' }> =>
      event.kind === 'status').at(-1)?.state;
  }

  connectionTransitions(state: 'connecting' | 'live' | 'reconnecting' | 'unpaired'): number {
    return this.connEvents.filter((event) => event.kind === 'status' && event.state === state).length;
  }

  /** Machine-readable dictation failures seen by the real connection. Stories
   * use this to distinguish a retryable admission race from an ASR/product
   * failure; the visible sentence deliberately does not expose protocol words. */
  dictationFailures(): Extract<ConnEvent, { kind: 'dictation-failed' }>[] {
    return this.connEvents.filter(
      (event): event is Extract<ConnEvent, { kind: 'dictation-failed' }> =>
        event.kind === 'dictation-failed',
    );
  }

  /** Closes the app's connection and every socket this phone opened.
   *
   *  Tearing down the server is not enough: the app reconnects on a backoff
   *  for the life of the test process, which is one intermittent failure
   *  already. Idempotent, because `story()`'s `finally` and an explicit call
   *  in a story can both reach it. */
  dispose(): void {
    if (this.disposed) return;
    this.disposed = true;
    this.pairing?.stop();
    this.restoreOn?.();
    this.app?.stop();
    for (const s of this.sockets) s.close();
    // Restored, or a later phone in the same document inherits this one's
    // stand-in and records its navigations into an array nobody is reading.
    this.restoreAssign?.();
    this.restoreAssign = null;
    this.restoreFetch?.();
    this.restoreFetch = null;
  }

  /** Feeds a message to the app's real `Conn` as though the server had sent
   *  it — through the same decrypt-then-dispatch path a live frame takes
   *  (gap detection, the cache, the `frame` event `app.ts` reacts to) —
   *  without the test needing the session's own encryption key, which lives
   *  only inside the `Conn` instance and is never exposed.
   *
   *  Only the decrypt step is stood in for; everything downstream of it,
   *  including the shape validation this exists to exercise, is the real
   *  `Conn` and the real `app.ts`. This is how a version skew across a
   *  deploy is reproduced in a story: the real server's own types make a
   *  malformed frame impossible to send, so the only way to prove the app
   *  survives one is to hand it one directly. */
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

  /** Does something on the app's own connection — the same Noise session, the
   *  same enrolled device, the same socket the screen above is drawn from.
   *
   *  The seam exists for one thing a story cannot otherwise reach: a frame
   *  **this device** sends that the app itself will never compose. A second
   *  enrolled device covers most of that ground and is the ordinary way to do
   *  it, but not all of it — anything the server keys on the *sending* device,
   *  and the alerts a bell draws from are exactly that, cannot be provoked from
   *  somebody else's session. A build one deploy behind sending a malformed
   *  frame is the real state being reproduced, and this is the honest stand-in
   *  for it: nothing here doctors the app, and the frame that reaches the
   *  server is a real one from a real enrolment.
   *
   *  Not a way to drive the app. A story that reaches through this to do what
   *  a control on the screen already does has stopped testing the screen. */
  asThisDevice(f: (conn: Conn) => void): void {
    if (!this.conn) throw new Error('no connection open yet');
    f(this.conn);
  }

  /** Loses the next chat receipt, the way an outage loses one, and nothing
   *  else. The next `chat_ack` frame on `control` really is sent by the
   *  server and really arrives on the link; it is only never handed to the
   *  app, which is all a receipt lost on the way back looks like from inside
   *  it. No restart and no race, and the app's deadline is its real one.
   *
   *  `release()` hands that same receipt to the app, as one that arrived
   *  late. Released before the receipt has arrived, the hold just ends. */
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

  /** The seq that follows what this phone's cache has already seen on
   *  `channel` — what a real next frame on it would carry. `deliverRawFrame`
   *  callers use this so an injected frame lands as the channel's next
   *  frame rather than as a jump that leaves a phantom gap recorded in the
   *  `Conn`'s own gap-tracking state, which happens purely from `seq` and
   *  is not aware the frame it is about was rejected. */
  nextSeq(channel: string): number {
    return this.cache.lastSeq(channel) + 1;
  }

  /** Takes the link away, the way a dropped cellular connection eventually
   *  does from the app's point of view: the socket ends and `Conn` hears a
   *  close with no warning. `Conn` cannot tell a clean close from a dead
   *  link either way — both reach it only as `onClose` — so closing the
   *  socket here exercises the same path a real drop does. Only the app's
   *  own reconnect logic (`Conn.scheduleReconnect`) can bring it back; this
   *  only takes it, so a story can watch what the app does with a
   *  confirmation sheet that was open when the link went. */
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

  /** Keeps the link away for a stretch, closing each reconnect as it opens,
   *  then lets the app back on. Returns once the outage is over — not once the
   *  app is back, which is on its own backoff and is the app's business to
   *  get right. */
  async holdLinkDown(ms: number): Promise<void> {
    this.takeLinkDown();
    try {
      await testWindow(ms, 'the outage is the length the story asked for');
    } finally {
      this.restoreLink();
    }
  }

  /** What is on the screen, as text. */
  screen(): string {
    return this.root.textContent ?? '';
  }

  /** The actual frames received by the app's own cache. Stories use this only
   *  to pin a server outcome when the corresponding UI intentionally uses a
   *  conservative summary, never as a substitute for observing the screen. */
  frames(channel: string) {
    return this.cache.frames(channel);
  }

  /** Monotonic request count from the real Conn, including across a cache
   * reset on reconnect. This distinguishes a fresh finished-row ask from a
   * cached row that merely remains drawable. */
  finishedRequestCount(kind: 'list' | 'ids'): number {
    return this.connEvents.filter((event) => event.kind === 'finished-children-started'
      && event.request.kind === kind).length;
  }

  /** The latest authoritative activity state seen for this resident. Kept
   *  beside the rendered shell assertion so a live interaction mode cannot
   *  stand in for the server's distinct Starting/Running words. */
  activityState(modelId: string): string | undefined {
    const state = this.activityRow(modelId)?.state;
    return typeof state === 'string' ? state : undefined;
  }

  /** Sequence of the latest models snapshot in the phone's actual cache.
   *  Stories use this to distinguish a future authoritative projection from
   *  one that happened before the control event they are checking. */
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

  private activityRow(modelId: string): Record<string, unknown> | undefined {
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

  /** The resident's own entry on the landing, which lists every top-level
   *  resident. It intentionally does not manufacture a flat-list row for old
   *  stories. */
  private revealResident(modelId: string): HTMLElement | null {
    return this.residentButton(modelId);
  }

  /** Opens a resident through whichever real route the workspace card offers:
   *  direct or inline. */
  openResident(modelId: string): void {
    const button = this.revealResident(modelId);
    if (!button) throw new Error(`no visible resident entry for ${modelId}; the screen reads: ${this.screen().slice(0, 400)}`);
    if ((button as HTMLButtonElement).disabled) throw new Error(`resident ${modelId} cannot be opened right now`);
    button.click();
  }

  private legacyResidentQuery(selector: string): { handled: false } | { handled: true; value: HTMLElement | null } {
    // The walkthroughs historically addressed a resident through the flat
    // list's `[data-model]` row. Resolve that test vocabulary to actual new
    // workspace nodes, without adding compatibility markup to the app.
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
      // The meta line prints the state as the app's word for it ("Handed
      // off"), not the wire word ("handed-off"), so the wire word is turned
      // into the app's before it is looked for.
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

  /** Taps a control, the way a thumb does. Refuses to tap what is not there or
   *  what is disabled: a story that "tapped" a missing button and carried on
   *  would report the failure several steps later, as something else. */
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

  /** Slides a slide-to-confirm the whole way and lets go, which is the only
   *  way Send and Stop can be fired now. Separate from `tap` on purpose: a tap
   *  on one of these must do nothing at all, and a story that could reach the
   *  action either way would not be able to tell the difference. */
  slide(selector: string): void {
    const el = this.$(selector);
    if (!el) throw new Error(`nothing to slide at ${selector}; the screen reads: ${this.screen().slice(0, 400)}`);
    if (el.getAttribute('aria-disabled') === 'true') throw new Error(`the control at ${selector} is disabled`);
    slideTrack(el);
  }

  /** Presses a slide-to-confirm's knob and lets go without going anywhere —
   *  the mis-touch the control exists to refuse, and the thing a `tap` (a bare
   *  `click`) cannot express, since a brushed screen produces a real pointer
   *  press and release. */
  brush(selector: string): void {
    const el = this.$(selector);
    if (!el) throw new Error(`nothing to brush at ${selector}; the screen reads: ${this.screen().slice(0, 400)}`);
    brushTrack(el);
  }

  /** Types into a field, including the `input` event a keystroke produces —
   *  which is what several controls listen to in order to enable themselves. */
  typeInto(selector: string, text: string): void {
    const el = this.$(selector) as HTMLInputElement | null;
    if (!el) throw new Error(`no field at ${selector}`);
    el.value = text;
    el.dispatchEvent(new Event('input', { bubbles: true }));
  }

  /** Waits until the control plane has stopped re-publishing the activity
   *  map — no new `models` frame on `control` for `quietMs`.
   *
   *  A launch is not one map frame but a short burst: the row appears, and
   *  then it is published again each time the resident's first output moves
   *  `last_activity` (measured at 71 ms and 134 ms after the row, in this
   *  suite's own trace store). A story that injects something right after
   *  "the row is listed" is therefore racing that burst, and any *valid* map
   *  frame clears the visible frame-error flag by design — so a banner that
   *  depends on the flag surviving until the next coalesced redraw is lost
   *  whenever the redraw is slower than the burst, which is exactly what a
   *  loaded machine produces. The count is kept in the closure rather than
   *  re-derived from the ring, so eviction can only ever leave it unchanged. */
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

  /** Waits until a freshly started resident can take a message: until this
   *  phone's activity map reads it `running`. Call it before a story's first
   *  send to a resident it has just started.
   *
   *  `stack.startResident` returns when `tunel-cp start` prints the id, which
   *  is when the unit starts, before the shim has connected. The control plane
   *  refuses a chat to a resident with no shim connection ("session not
   *  connected") and neither queues nor retries it, so a story that sends at
   *  once races the resident's start-up and loses whenever the machine is
   *  slow. `running` is written only after the harness has spoken on a
   *  connection registered after the launch, so it implies the shim is
   *  connected. Read from the activity map rather than the row, so it holds on
   *  whichever screen the phone is showing. */
  async untilTakesMessages(modelId: string): Promise<void> {
    await this.until(
      `${modelId} is running and can take a message`,
      () => this.activityState(modelId) === 'running',
      RESIDENT_START_WAIT_MS,
    );
  }

  /** Waits for the screen to say something. The failure carries what the
   *  screen ended up showing — read *after* the wait, since what it showed
   *  before it is not the evidence anybody needs. */
  async until(what: string, f: () => unknown, timeoutMs?: number): Promise<void> {
    try {
      await until(what, () => Boolean(f()), timeoutMs);
    } catch (e) {
      throw new Error(`${(e as Error).message}\nthe screen reads: ${this.screen().slice(0, 600)}`);
    }
  }
}
