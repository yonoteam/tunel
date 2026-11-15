// Test-only XX responder — mirrors the tunneld server handshake so tests can
// establish a real transport Session with the client XXInitiator.
// NOT for production use; lives outside src/ on purpose.
import { blake2s } from '@vendor/@noble/hashes/blake2.js';
import { hmac } from '@vendor/@noble/hashes/hmac.js';
import { chacha20poly1305 } from '@vendor/@noble/ciphers/chacha.js';
import { x25519 } from '@vendor/@noble/curves/ed25519.js';
import { Session } from '../../src/noise.js';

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

// Test-only XX responder: read e; write e, ee, s, es (+payload); read s, se (+payload); split.
export class XXResponder {
  private s: { priv: Uint8Array; pub: Uint8Array };
  private e: { priv: Uint8Array; pub: Uint8Array } | null = null;
  private re: Uint8Array | null = null;
  private rs: Uint8Array | null = null;
  private ss = new SymmetricState('Noise_XX_25519_ChaChaPoly_BLAKE2s');
  constructor(staticPriv: Uint8Array) {
    this.s = { priv: staticPriv, pub: x25519.getPublicKey(staticPriv) };
    this.ss.mixHash(new Uint8Array(0)); // MixHash(prologue), empty
  }
  readMsg1(msg: Uint8Array): Uint8Array {
    let o = 0;
    this.re = msg.slice(o, o + 32); o += 32;
    this.ss.mixHash(this.re);
    return this.ss.decryptAndHash(msg.slice(o));
  }
  writeMsg2(): Uint8Array {
    const priv = x25519.utils.randomSecretKey();
    this.e = { priv, pub: x25519.getPublicKey(priv) };
    this.ss.mixHash(this.e.pub);
    this.ss.mixKey(dh(this.e.priv, this.re!)); // ee
    const encStatic = this.ss.encryptAndHash(this.s.pub); // s
    this.ss.mixKey(dh(this.s.priv, this.re!)); // es
    const payload = this.ss.encryptAndHash(new Uint8Array(0));
    return cat(this.e.pub, encStatic, payload);
  }
  handshakeHashAfterMsg2(): Uint8Array { return this.ss.h.slice(); }
  readMsg3(msg: Uint8Array): Uint8Array {
    let o = 0;
    const encStatic = msg.slice(o, o + 48); o += 48;
    this.rs = this.ss.decryptAndHash(encStatic); // s
    this.ss.mixKey(dh(this.e!.priv, this.rs)); // se
    return this.ss.decryptAndHash(msg.slice(o));
  }
  intoSession(): Session {
    const [k1, k2] = this.ss.split();
    // Mirror of the initiator: initiator does new Session(k1, k2) (send k1, recv k2),
    // so the responder must swap: send k2, recv k1.
    return new Session(k2!, k1!);
  }
  remoteStatic(): Uint8Array { return this.rs!; }
}
