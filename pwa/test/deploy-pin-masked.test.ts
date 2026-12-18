// @vitest-environment jsdom
// Compose real views, app handlers, Conn/ConnDeploy, IndexedDB storage and
// real key crypto at the cheapest Argon2 profile the store accepts. Only
// resume's external connection establishment is replaced with the existing paired-connection fixture's Noise session.
import { test, expect, vi, beforeEach, afterEach } from 'vitest';
import 'fake-indexeddb/auto';
import { IDBFactory } from 'fake-indexeddb';
import { ed25519 } from '@vendor/@noble/curves/ed25519.js';
import { hexToBytes } from '@vendor/@noble/hashes/utils.js';
import { Conn, type ConnEvent, type Transport } from '../src/connection/conn.js';
import { TraceCache } from '../src/cache.js';
import { generateDeviceKeys } from '../src/identity.js';
import { loadDeployKey } from '../src/store.js';
import { deployInnerString, rootInnerString } from '../src/deploy-identity.js';
import { pairedConn, serverSend, readReader, fromB64, rootFrame, ROOT_CARD } from './helpers/conn-fixture.js';
import { stopsAppsAfterEach } from './helpers/stop-apps.js';
import { slide } from './gesture.js';
import type { Frame } from '../src/wire.js';

// Each derivation costs over a second in jsdom, and a case makes three.
const CHEAP_ARGON2 = { t: 1, m: 8192, p: 1, dkLen: 32 };
vi.mock('../src/deploy-identity.js', async (importOriginal) => {
  const real = await importOriginal<typeof import('../src/deploy-identity.js')>();
  return {
    ...real,
    wrapDeployKey: (priv: Uint8Array, pin: string, onProgress?: (fraction: number) => void) =>
      real.wrapDeployKey(priv, pin, onProgress, CHEAP_ARGON2),
  };
});

document.body.innerHTML = '<div id="app"></div>';
const opened = stopsAppsAfterEach();
beforeEach(() => { vi.stubGlobal('indexedDB', new IDBFactory()); });
afterEach(() => { vi.restoreAllMocks(); vi.unstubAllGlobals(); });

function node<T extends HTMLElement = HTMLElement>(root: HTMLElement, marker: string): T {
  const found = root.querySelector<T>(`[data-${marker}]`);
  expect(found, marker).not.toBeNull();
  return found!;
}

function typePin(input: HTMLInputElement, pin: string): void {
  expect(input.type).toBe('password');
  expect(input.inputMode).toBe('numeric');
  expect(input.disabled).toBe(false);
  input.value = pin;
  input.dispatchEvent(new Event('input', { bubbles: true }));
}

async function openApp() {
  const { run, initialStartup } = await import('../src/app.js');
  await initialStartup;
  const paired = pairedConn();
  // These are the same private transport/session seams used by pairedConn.
  // Rebind incoming bytes to the app's own Conn; every request method stays real.
  type Connected = {
    session: unknown; transport: Transport;
    onTransport(bytes: Uint8Array): void; emit(event: ConnEvent): void;
  };
  const established = paired.conn as unknown as Connected;
  vi.spyOn(Conn.prototype, 'resume').mockImplementation(async function (this: Conn) {
    const connection = this as unknown as Connected;
    connection.session = established.session;
    connection.transport = established.transport;
    connection.transport.onBinary(bytes => connection.onTransport(bytes));
    connection.emit({ kind: 'status', state: 'live' });
  });
  const frames = readReader(paired.sent, paired.serverSession, null);
  const send = (frame: Frame): void => serverSend(paired.feed, paired.serverSession, { op: 'frame', frame });
  const keys = generateDeviceKeys();
  const root = document.createElement('div');
  opened(await run({ serverPubHex: 'ab'.repeat(32), deviceId: keys.deviceId, wsUrl: 'wss://example.test/ws' },
    keys, new TraceCache(64), root));
  opened({ stop: () => paired.conn.dispose() });
  return { root, keys, frames, send };
}

const PIN = '073190';
const WRONG_PIN = '864205';

async function setUpKey(root: HTMLElement, frames: () => Frame[], checkMismatch: boolean): Promise<Uint8Array> {
  node(root, 'open-settings').click();
  node(root, 'deploy-enroll-toggle').click();
  const first = node<HTMLInputElement>(root, 'deploy-enroll-pin');
  const second = node<HTMLInputElement>(root, 'deploy-enroll-pin2');
  typePin(first, PIN);
  expect(await loadDeployKey()).toBeNull();
  if (checkMismatch) {
    typePin(second, WRONG_PIN);
    node<HTMLButtonElement>(root, 'deploy-enroll-submit').click();
    expect(node(root, 'deploy-enroll-mismatch').hidden).toBe(false);
    expect(await loadDeployKey()).toBeNull();
    expect(frames().filter(frame => frame.type === 'deploy_enroll')).toHaveLength(0);
  }

  // Observe completion of the real send, rather than waiting a guessed interval
  // for Argon2id or replacing the enrollment handler with a known-PIN helper.
  let enrolled!: () => void;
  const enrollment = new Promise<void>(resolve => { enrolled = resolve; });
  const enroll = Conn.prototype.sendDeployEnroll;
  vi.spyOn(Conn.prototype, 'sendDeployEnroll').mockImplementation(function (this: Conn, publicHex) {
    const nonce = enroll.call(this, publicHex);
    enrolled();
    return nonce;
  });
  typePin(second, PIN);
  node<HTMLButtonElement>(root, 'deploy-enroll-submit').click();
  await enrollment;
  const wrapped = (await loadDeployKey())!;
  expect(wrapped.argon2).toEqual(CHEAP_ARGON2);
  const enrollmentFrame = frames().find(frame => frame.type === 'deploy_enroll')!;
  expect(JSON.parse((enrollmentFrame.body as { payload: string }).payload).deploy_pub).toBe(wrapped.public_hex);
  expect(first.value).toBe('');
  expect(second.value).toBe('');
  node(root, 'settings-back').click();
  return hexToBytes(wrapped.public_hex!);
}

// Each independent case has three real derivations: the UI's
// setup wrap, a wrong-PIN approval, then an authenticated correct-PIN approval.
// The signature under the enrolled public key proves the latter unwrap.
test.each(['deploy', 'root'] as const)('masked setup and %s approval use the typed PIN for wrapping and signing', async (kind) => {
  const { root, keys, frames, send } = await openApp();
  const publicKey = await setUpKey(root, frames, kind === 'deploy');
  const deploy = {
    request_id: 'masked-deploy', bundle_sha256: 'a'.repeat(64), short_hash: 'aaaaaaaa', serial: 7,
    targets: [{ name: 'tunel-cp', bytes: 10 }], staged_at: Date.now(), expires_at: Date.now() + 60_000,
    provenance: 'ci',
  };
  const command = { ...ROOT_CARD, requested_at: Date.now(), expires_at: Date.now() + 60_000 };
  send(rootFrame(1, `${kind}_card`, kind === 'deploy' ? deploy : command));
  await vi.waitFor(() => expect(root.querySelector(`[data-${kind}-slide]`)).not.toBeNull());
  slide(node(root, `${kind}-slide`));
  const input = node<HTMLInputElement>(root, `${kind}-pin`);
  const deployResponse = vi.spyOn(Conn.prototype, 'sendDeployResponse');
  const rootResponse = vi.spyOn(Conn.prototype, 'answerRoot');
  const result = () => (kind === 'deploy' ? deployResponse : rootResponse).mock.results.at(-1)!.value;
  typePin(input, WRONG_PIN);
  node<HTMLButtonElement>(root, `${kind}-submit`).click();
  expect(await result()).toEqual(kind === 'deploy' ? null : { notSent: 'wrong-pin' });
  expect(node(root, `${kind}-pin-error`).hidden).toBe(false);
  expect(frames().filter(frame => frame.type === `${kind}_response`)).toHaveLength(0);
  typePin(input, PIN);
  node<HTMLButtonElement>(root, `${kind}-submit`).click();
  expect(await result()).toEqual(kind === 'deploy' ? expect.any(String) : { nonce: expect.any(String) });
  const approvals = frames().filter(frame => frame.type === `${kind}_response`);
  expect(approvals).toHaveLength(1);

  const encode = (value: string): Uint8Array => new TextEncoder().encode(value);
  const body = approvals[0]!.body as { payload: string; sig: string };
  expect(ed25519.verify(fromB64(body.sig), encode(body.payload), keys.signPub)).toBe(true);
  const payload = JSON.parse(body.payload);
  expect(payload.action).toBe(kind === 'deploy' ? 'deploy' : 'root_response');
  expect(payload.request_id).toBe(kind === 'deploy' ? deploy.request_id : command.request_id);
  const inner = kind === 'deploy' ? deployInnerString(deploy.request_id, deploy.bundle_sha256, deploy.serial)
    : rootInnerString(command.request_id, command.argv, command.cwd);
  expect(ed25519.verify(fromB64(payload[`${kind === 'deploy' ? 'deploy' : 'root'}_sig`]), encode(inner), publicKey)).toBe(true);
}, 20_000);
