/**
 * The wire half of the launch wheel: the signed ask for one harness row's
 * models, what correlates to it, and what a refusal or a silence becomes.
 *
 * The operator's words, verbatim:
 *   "this model picker could be generalised to both Claude Code and Codex, so
 *    that users can choose from launch"
 *
 * The paired-connection harness is `helpers/conn-fixture.ts`, shared with
 * `conn.test.ts` and the other request-family suites; this suite runs it with
 * the 64-record cache it always used.
 */
import { test, expect, vi, describe, afterEach } from 'vitest';
import { readFileSync } from 'node:fs';
import path from 'node:path';
import { launchModelsAnswerTimeoutMs, type Conn, type ConnEvent } from '../src/conn.js';
import { PROTO_V, type Frame } from '../src/wire.js';
import { pairedConn, serverSend } from './helpers/conn-fixture.js';

function launchStack(): {
  conn: Conn; events: ConnEvent[];
  send(frame: Frame): void; lastSent(): { op: string; frame: Frame };
} {
  const { conn, events, sent, feed, serverSession } = pairedConn({ cacheSize: 64 });
  const send = (frame: Frame) => serverSend(feed, serverSession, { op: 'frame', frame });
  const lastSent = () => JSON.parse(
    new TextDecoder().decode(serverSession.decrypt(sent[sent.length - 1] as Uint8Array)),
  ) as { op: string; frame: Frame };
  return { conn, events, send, lastSent };
}

function answer(nonce: string, body: Record<string, unknown> = {}): Frame {
  return {
    v: PROTO_V, channel: 'control', seq: 0, ts: Date.now(),
    type: 'launch_models_answer', content_type: 'application/json',
    body: { nonce, models: [{ id: 'opus', label: 'opus' }], recent: [], unreachable: false, ...body },
  };
}

let refusalSeq = 0;
function refusal(nonce?: string, because = 'stale'): Frame {
  refusalSeq += 1;
  return {
    v: PROTO_V, channel: 'control', seq: refusalSeq, ts: Date.now(),
    type: 'refused', content_type: 'application/json',
    body: { command: 'launch_models', because, ...(nonce !== undefined ? { nonce } : {}) },
  };
}

const ofKind = (events: ConnEvent[], kind: string) => events.filter((e) => e.kind === kind);

afterEach(() => { vi.useRealTimers(); });

describe('asking for a harness row’s models', () => {
  test('askLaunchModels signs launch_models with the row, a fresh nonce and a stamp', () => {
    const { conn, lastSent } = launchStack();
    const first = conn.askLaunchModels({ harness: 'codex', provider: 'ollama' });
    const out = lastSent();
    expect(out.frame.type).toBe('launch_models');
    const body = out.frame.body as { payload: string; sig: string };
    expect(body.sig).toBeTruthy();
    const payload = JSON.parse(body.payload) as Record<string, unknown>;
    expect(payload).toMatchObject({ action: 'launch_models', harness: 'codex', provider: 'ollama', nonce: first });
    expect(typeof payload.issued_at).toBe('number');
    expect(payload.issued_at as number).toBeGreaterThan(0);

    const second = conn.askLaunchModels({ harness: 'claude-code' });
    const p2 = JSON.parse((lastSent().frame.body as { payload: string }).payload) as Record<string, unknown>;
    expect(second).not.toBe(first);
    expect(p2.nonce).toBe(second);
    expect(p2.harness).toBe('claude-code');
    // No provider is carried for a row that has none: the server's struct
    // refuses unknown fields, and an empty one would name a provider.
    expect('provider' in p2).toBe(false);
    conn.dispose();
  });

  test('a new ask supersedes the previous one, and a late answer to it is dropped', () => {
    const { conn, events, send } = launchStack();
    const a = conn.askLaunchModels({ harness: 'codex' })!;
    const b = conn.askLaunchModels({ harness: 'codex' })!;
    send(answer(a));
    expect(ofKind(events, 'launch-models')).toEqual([]);
    send(answer(b));
    expect(ofKind(events, 'launch-models')).toEqual([{
      kind: 'launch-models', nonce: b,
      answer: { nonce: b, models: [{ id: 'opus', label: 'opus' }], recent: [], unreachable: false },
    }]);
    // Answered once; a repeat settles nothing.
    send(answer(b));
    expect(ofKind(events, 'launch-models')).toHaveLength(1);
    conn.dispose();
  });

  test('a refusal settles only the ask whose nonce it carries', () => {
    vi.useFakeTimers();
    const { conn, events, send } = launchStack();
    // A goes out and is accepted but slow; B goes out and is refused at once.
    const a = conn.askLaunchModels({ harness: 'codex' })!;
    const b = conn.askLaunchModels({ harness: 'claude-code' })!;
    send(refusal(b, 'stale'));
    expect(ofKind(events, 'launch-models-refused')).toEqual([
      { kind: 'launch-models-refused', nonce: b, because: 'stale' },
    ]);
    // A is not current, so its answer arriving later is dropped.
    send(answer(a));
    expect(ofKind(events, 'launch-models')).toEqual([]);
    // B's wait ended with the refusal: no deadline fires for it afterwards.
    vi.advanceTimersByTime(launchModelsAnswerTimeoutMs + 1000);
    expect(ofKind(events, 'launch-models-unanswered')).toEqual([]);

    // With A current, a refusal of another ask leaves it alone and its answer lands.
    const a2 = conn.askLaunchModels({ harness: 'codex' })!;
    send(refusal(b));
    send(answer(a2));
    expect(ofKind(events, 'launch-models').map((e) => (e as { nonce: string }).nonce)).toEqual([a2]);

    // A refusal carrying an older ask's nonce never touches the newer one.
    const c = conn.askLaunchModels({ harness: 'codex' })!;
    const d = conn.askLaunchModels({ harness: 'codex' })!;
    send(refusal(c));
    expect(ofKind(events, 'launch-models-refused')).toHaveLength(1);
    send(answer(d));
    expect(ofKind(events, 'launch-models').map((e) => (e as { nonce: string }).nonce)).toEqual([a2, d]);

    // A refusal with no nonce (an older server) changes nothing; the deadline covers it.
    const e = conn.askLaunchModels({ harness: 'codex' })!;
    send(refusal(undefined));
    expect(ofKind(events, 'launch-models-refused')).toHaveLength(1);
    send(answer(e));
    expect(ofKind(events, 'launch-models').map((x) => (x as { nonce: string }).nonce)).toEqual([a2, d, e]);
    conn.dispose();
  });

  test('the deadline raises launch-models-unanswered once', () => {
    vi.useFakeTimers();
    const { conn, events, send } = launchStack();
    const n = conn.askLaunchModels({ harness: 'codex' })!;
    vi.advanceTimersByTime(launchModelsAnswerTimeoutMs - 1);
    expect(ofKind(events, 'launch-models-unanswered')).toEqual([]);
    vi.advanceTimersByTime(1);
    expect(ofKind(events, 'launch-models-unanswered')).toEqual([{ kind: 'launch-models-unanswered', nonce: n }]);
    vi.advanceTimersByTime(launchModelsAnswerTimeoutMs * 3);
    send(answer(n));
    expect(ofKind(events, 'launch-models-unanswered')).toHaveLength(1);
    expect(ofKind(events, 'launch-models')).toEqual([]);
    conn.dispose();
  });

  test('an unreadable answer reads as unreachable', () => {
    const { conn, events, send } = launchStack();
    const n = conn.askLaunchModels({ harness: 'codex' })!;
    send(answer(n, { models: 'opus' }));
    expect(ofKind(events, 'launch-models')).toEqual([{
      kind: 'launch-models', nonce: n,
      answer: { nonce: n, models: [], recent: [], unreachable: true },
    }]);
    conn.dispose();
  });

  test('the deadline sits above the slowest server path', () => {
    // The control plane answers within the longest of its own deadlines on
    // this path: the harness probe that lists a Codex offer, Ollama on this
    // computer, and the catalogue on ollama.com. Read from the Rust, so a
    // server deadline raised there fails here rather than on a phone.
    const repo = path.resolve(__dirname, '..', '..');
    const src = (f: string) => readFileSync(path.join(repo, f), 'utf8');
    const ms = (f: string, name: string): number => {
      const dur = new RegExp(`pub const ${name}: Duration = Duration::from_(secs|millis)\\((\\d+)\\)`).exec(src(f));
      if (dur) return dur[1] === 'secs' ? Number(dur[2]) * 1000 : Number(dur[2]);
      const int = new RegExp(`pub const ${name}: i64 = ([\\d_]+);`).exec(src(f));
      if (int) return Number(int[1]!.replace(/_/g, ''));
      throw new Error(`${name} not found in ${f}`);
    };
    const slowest = Math.max(
      ms('crates/tunel-cp/src/usage.rs', 'DEADLINE_MS'),
      ms('crates/tunel-cp/src/ollama.rs', 'OLLAMA_TIMEOUT'),
      ms('crates/tunel-cp/src/ollama.rs', 'OLLAMA_CATALOG_TIMEOUT'),
    );
    expect(launchModelsAnswerTimeoutMs).toBeGreaterThan(slowest + 2000);
  });
});

describe('the launch it ends in', () => {
  test('sendLaunch carries harness_model without a provider for Claude Code and Codex', () => {
    const { conn, lastSent } = launchStack();
    // Each sent frame is decrypted exactly once: the session's nonce counts.
    const send = (...a: Parameters<typeof conn.sendLaunch>) => {
      conn.sendLaunch(...a);
      return JSON.parse((lastSent().frame.body as { payload: string }).payload) as Record<string, unknown>;
    };
    const claude = send('/p', false, 'claude-code', '', false, { harnessModel: 'opus' });
    expect(claude).toMatchObject({ action: 'launch', harness: 'claude-code', harness_model: 'opus' });
    expect('provider' in claude).toBe(false);
    const codex = send('/p', false, 'codex', '', false, { harnessModel: 'gpt-5.5' });
    expect(codex).toMatchObject({ harness: 'codex', harness_model: 'gpt-5.5' });
    expect('provider' in codex).toBe(false);
    expect(send('/p', false, 'codex', '', false, { provider: 'ollama', harnessModel: 'glm-5.3' }))
      .toMatchObject({ harness: 'codex', provider: 'ollama', harness_model: 'glm-5.3' });
    // With no model the launch carries neither: the harness's own default.
    expect('harness_model' in send('/p', false, 'codex', '', false)).toBe(false);
    conn.dispose();
  });
});
