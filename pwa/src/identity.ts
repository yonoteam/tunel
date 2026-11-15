import { ed25519, x25519 } from '@vendor/@noble/curves/ed25519.js';
import { bytesToHex } from '@vendor/@noble/hashes/utils.js';

export interface DeviceKeys {
  signPriv: Uint8Array;
  signPub: Uint8Array;
  deviceId: string;
  noisePriv: Uint8Array;
  noisePub: Uint8Array;
}

export function hex(u8: Uint8Array): string { return bytesToHex(u8); }
export function b64(u8: Uint8Array): string {
  let s = '';
  for (const byte of u8) s += String.fromCharCode(byte);
  return btoa(s);
}
function fromHex(s: string): Uint8Array {
  const out = new Uint8Array(s.length / 2);
  for (let i = 0; i < out.length; i++) out[i] = parseInt(s.slice(i * 2, i * 2 + 2), 16);
  return out;
}

export function generateDeviceKeys(): DeviceKeys {
  const signPriv = ed25519.utils.randomSecretKey();
  const signPub = ed25519.getPublicKey(signPriv);
  const noisePriv = x25519.utils.randomSecretKey();
  const noisePub = x25519.getPublicKey(noisePriv);
  return { signPriv, signPub, deviceId: hex(signPub), noisePriv, noisePub };
}

export function signPop(keys: DeviceKeys, handshakeHash: Uint8Array): string {
  return b64(ed25519.sign(handshakeHash, keys.signPriv));
}

export function signedBody(keys: DeviceKeys, payload: unknown): { payload: string; sig: string } {
  const s = JSON.stringify(payload);
  const sig = ed25519.sign(new TextEncoder().encode(s), keys.signPriv);
  return { payload: s, sig: b64(sig) };
}

const DB = 'tunel';
const STORE = 'keys';
const KEY = 'device';

function openDb(): Promise<IDBDatabase> {
  return new Promise((resolve, reject) => {
    const req = indexedDB.open(DB, 1);
    req.onupgradeneeded = () => {
      if (!req.result.objectStoreNames.contains(STORE)) req.result.createObjectStore(STORE);
    };
    req.onsuccess = () => resolve(req.result);
    req.onerror = () => reject(req.error);
  });
}
function idbGet<T>(db: IDBDatabase, key: string): Promise<T | undefined> {
  return new Promise((resolve, reject) => {
    const r = db.transaction(STORE, 'readonly').objectStore(STORE).get(key);
    r.onsuccess = () => resolve(r.result as T | undefined);
    r.onerror = () => reject(r.error);
  });
}
function idbPut(db: IDBDatabase, key: string, val: unknown): Promise<void> {
  return new Promise((resolve, reject) => {
    const r = db.transaction(STORE, 'readwrite').objectStore(STORE).put(val, key);
    r.onsuccess = () => resolve();
    r.onerror = () => reject(r.error);
  });
}

interface StoredKeys { signPriv: string; noisePriv: string }

export async function loadOrCreateDeviceKeys(): Promise<DeviceKeys> {
  const db = await openDb();
  const existing = await idbGet<StoredKeys>(db, KEY);
  if (existing) {
    const signPriv = fromHex(existing.signPriv);
    const noisePriv = fromHex(existing.noisePriv);
    return {
      signPriv, signPub: ed25519.getPublicKey(signPriv), deviceId: hex(ed25519.getPublicKey(signPriv)),
      noisePriv, noisePub: x25519.getPublicKey(noisePriv),
    };
  }
  const keys = generateDeviceKeys();
  await idbPut(db, KEY, { signPriv: hex(keys.signPriv), noisePriv: hex(keys.noisePriv) } satisfies StoredKeys);
  return keys;
}
