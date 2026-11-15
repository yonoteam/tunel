// Hand-written Noise (XX + IK) initiator on vendored @noble primitives.
// Suite: Noise_{XX,IK}_25519_ChaChaPoly_BLAKE2s (Noise spec rev 34).
// Hand-written because no browser Noise library was interoperable with the
// daemon's suite; every step is therefore pinned by the tests beside it, and
// by an integration test that completes a real handshake against tunneld.
import { blake2s } from '@vendor/@noble/hashes/blake2.js';
import { hmac } from '@vendor/@noble/hashes/hmac.js';
import { chacha20poly1305 } from '@vendor/@noble/ciphers/chacha.js';
import { x25519 } from '@vendor/@noble/curves/ed25519.js';

const HASHLEN = 32;

function cat(...arrs: Uint8Array[]): Uint8Array {
  const total = arrs.reduce((n, a) => n + a.length, 0);
  const out = new Uint8Array(total);
  let o = 0;
  for (const a of arrs) { out.set(a, o); o += a.length; }
  return out;
}
const hash = (data: Uint8Array): Uint8Array => blake2s(data);
const hmacB = (key: Uint8Array, msg: Uint8Array): Uint8Array => hmac(blake2s, key, msg);
const dh = (priv: Uint8Array, pub: Uint8Array): Uint8Array => x25519.getSharedSecret(priv, pub);

// 12-byte nonce: 4 zero bytes || 8-byte little-endian counter n.
function nonceBytes(n: number): Uint8Array {
  const nb = new Uint8Array(12);
  new DataView(nb.buffer).setBigUint64(4, BigInt(n), true);
  return nb;
}

function hkdf(ck: Uint8Array, ikm: Uint8Array, num: 2 | 3): Uint8Array[] {
  const temp = hmacB(ck, ikm);
  const o1 = hmacB(temp, Uint8Array.of(1));
  const o2 = hmacB(temp, cat(o1, Uint8Array.of(2)));
  if (num === 2) return [o1, o2];
  const o3 = hmacB(temp, cat(o2, Uint8Array.of(3)));
  return [o1, o2, o3];
}

class SymmetricState {
  h: Uint8Array;
  ck: Uint8Array;
  k: Uint8Array | null = null;
  n = 0;
  constructor(protocolName: string) {
    const pn = new TextEncoder().encode(protocolName);
    this.h = pn.length <= HASHLEN ? cat(pn, new Uint8Array(HASHLEN - pn.length)) : hash(pn);
    this.ck = this.h.slice();
  }
  mixHash(data: Uint8Array): void { this.h = hash(cat(this.h, data)); }
  mixKey(dhOut: Uint8Array): void {
    const [ck, tempK] = hkdf(this.ck, dhOut, 2);
    this.ck = ck!; this.k = tempK!; this.n = 0;
  }
  encryptAndHash(pt: Uint8Array): Uint8Array {
    let ct: Uint8Array;
    if (this.k) { ct = chacha20poly1305(this.k, nonceBytes(this.n), this.h).encrypt(pt); this.n += 1; }
    else ct = pt;
    this.mixHash(ct);
    return ct;
  }
  decryptAndHash(ct: Uint8Array): Uint8Array {
    let pt: Uint8Array;
    if (this.k) { pt = chacha20poly1305(this.k, nonceBytes(this.n), this.h).decrypt(ct); this.n += 1; }
    else pt = ct;
    this.mixHash(ct);
    return pt;
  }
  split(): Uint8Array[] { return hkdf(this.ck, new Uint8Array(0), 2); }
}

class CipherState {
  constructor(private k: Uint8Array, private n = 0) {}
  encrypt(pt: Uint8Array): Uint8Array {
    const ct = chacha20poly1305(this.k, nonceBytes(this.n), new Uint8Array(0)).encrypt(pt);
    this.n += 1; return ct;
  }
  decrypt(ct: Uint8Array): Uint8Array {
    const pt = chacha20poly1305(this.k, nonceBytes(this.n), new Uint8Array(0)).decrypt(ct);
    this.n += 1; return pt;
  }
}

export class Session {
  private send: CipherState;
  private recv: CipherState;
  constructor(k1: Uint8Array, k2: Uint8Array) { this.send = new CipherState(k1); this.recv = new CipherState(k2); }
  encrypt(pt: Uint8Array): Uint8Array { return this.send.encrypt(pt); }
  decrypt(ct: Uint8Array): Uint8Array { return this.recv.decrypt(ct); }
}

export class XXInitiator {
  private s: { priv: Uint8Array; pub: Uint8Array };
  private e: { priv: Uint8Array; pub: Uint8Array } | null = null;
  private re: Uint8Array | null = null;
  private rs: Uint8Array | null = null;
  private ss = new SymmetricState('Noise_XX_25519_ChaChaPoly_BLAKE2s');
  constructor(staticPriv: Uint8Array) {
    this.s = { priv: staticPriv, pub: x25519.getPublicKey(staticPriv) };
    this.ss.mixHash(new Uint8Array(0)); // MixHash(prologue), empty
  }
  writeMsg1(): Uint8Array {
    const priv = x25519.utils.randomSecretKey();
    this.e = { priv, pub: x25519.getPublicKey(priv) };
    this.ss.mixHash(this.e.pub);
    const payload = this.ss.encryptAndHash(new Uint8Array(0));
    return cat(this.e.pub, payload);
  }
  readMsg2(msg: Uint8Array): Uint8Array {
    let o = 0;
    this.re = msg.slice(o, o + 32); o += 32;
    this.ss.mixHash(this.re);
    this.ss.mixKey(dh(this.e!.priv, this.re)); // ee
    const encStatic = msg.slice(o, o + 48); o += 48;
    this.rs = this.ss.decryptAndHash(encStatic); // s
    this.ss.mixKey(dh(this.e!.priv, this.rs)); // es
    return this.ss.decryptAndHash(msg.slice(o));
  }
  handshakeHash(): Uint8Array { return this.ss.h.slice(); }
  writeMsg3(payload: Uint8Array = new Uint8Array(0)): Uint8Array {
    const encStatic = this.ss.encryptAndHash(this.s.pub); // s
    this.ss.mixKey(dh(this.s.priv, this.re!)); // se
    const encPayload = this.ss.encryptAndHash(payload);
    return cat(encStatic, encPayload);
  }
  intoSession(): Session { const [k1, k2] = this.ss.split(); return new Session(k1!, k2!); }
  remoteStatic(): Uint8Array { return this.rs!; }
}

export class IKInitiator {
  private s: { priv: Uint8Array; pub: Uint8Array };
  private rs: Uint8Array;
  private e: { priv: Uint8Array; pub: Uint8Array } | null = null;
  private re: Uint8Array | null = null;
  private ss = new SymmetricState('Noise_IK_25519_ChaChaPoly_BLAKE2s');
  constructor(staticPriv: Uint8Array, remoteStatic: Uint8Array) {
    this.s = { priv: staticPriv, pub: x25519.getPublicKey(staticPriv) };
    this.rs = remoteStatic;
    this.ss.mixHash(new Uint8Array(0)); // MixHash(prologue), empty
    this.ss.mixHash(this.rs); // pre-message: <- s
  }
  writeMsg1(payload: Uint8Array = new Uint8Array(0)): Uint8Array {
    const priv = x25519.utils.randomSecretKey();
    this.e = { priv, pub: x25519.getPublicKey(priv) };
    this.ss.mixHash(this.e.pub); // e
    this.ss.mixKey(dh(this.e.priv, this.rs)); // es
    const encStatic = this.ss.encryptAndHash(this.s.pub); // s
    this.ss.mixKey(dh(this.s.priv, this.rs)); // ss
    const encPayload = this.ss.encryptAndHash(payload);
    return cat(this.e.pub, encStatic, encPayload);
  }
  readMsg2(msg: Uint8Array): Uint8Array {
    let o = 0;
    this.re = msg.slice(o, o + 32); o += 32;
    this.ss.mixHash(this.re); // e
    this.ss.mixKey(dh(this.e!.priv, this.re)); // ee
    this.ss.mixKey(dh(this.s.priv, this.re)); // se
    return this.ss.decryptAndHash(msg.slice(o));
  }
  handshakeHash(): Uint8Array { return this.ss.h.slice(); }
  intoSession(): Session { const [k1, k2] = this.ss.split(); return new Session(k1!, k2!); }
}
