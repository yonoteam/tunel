/** Verify launch-model requests, nonce correlation, refusals and deadlines for Claude
 * Code and Codex using the shared paired fixture in `helpers/conn-fixture.ts`.
 * The operator requested model choice at launch for both harnesses.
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
    // Omit an absent provider. An empty provider names a value rather than selecting
    // the harness default, and the server rejects unknown fields.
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
    send(answer(b));
    expect(ofKind(events, 'launch-models')).toHaveLength(1);
    conn.dispose();
  });

  test('a refusal settles only the ask whose nonce it carries', () => {
    vi.useFakeTimers();
    const { conn, events, send } = launchStack();
    const a = conn.askLaunchModels({ harness: 'codex' })!;
    const b = conn.askLaunchModels({ harness: 'claude-code' })!;
    send(refusal(b, 'stale'));
    expect(ofKind(events, 'launch-models-refused')).toEqual([
      { kind: 'launch-models-refused', nonce: b, because: 'stale' },
    ]);
    send(answer(a));
    expect(ofKind(events, 'launch-models')).toEqual([]);
    vi.advanceTimersByTime(launchModelsAnswerTimeoutMs + 1000);
    expect(ofKind(events, 'launch-models-unanswered')).toEqual([]);

    const a2 = conn.askLaunchModels({ harness: 'codex' })!;
    send(refusal(b));
    send(answer(a2));
    expect(ofKind(events, 'launch-models').map((e) => (e as { nonce: string }).nonce)).toEqual([a2]);

    const c = conn.askLaunchModels({ harness: 'codex' })!;
    const d = conn.askLaunchModels({ harness: 'codex' })!;
    send(refusal(c));
    expect(ofKind(events, 'launch-models-refused')).toHaveLength(1);
    send(answer(d));
    expect(ofKind(events, 'launch-models').map((e) => (e as { nonce: string }).nonce)).toEqual([a2, d]);

    // Legacy refusals without a nonce cannot settle the current request. Its deadline
    // remains the fallback.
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
    // Compare against the deadlines Rust generates for the Codex harness probe, local
    // Ollama and the cloud catalogue. Raising a server deadline must fail this check
    // before the phone times out too early.
    const c = JSON.parse(readFileSync(
      path.resolve(__dirname, '..', '..', 'crates/tunel-cp/tests/constants.json'), 'utf8'));
    const slowest = Math.max(c.usage_deadline_ms, c.ollama_timeout_ms, c.ollama_catalog_timeout_ms);
    expect(launchModelsAnswerTimeoutMs).toBeGreaterThan(slowest + 2000);
  });
});

describe('the launch it ends in', () => {
  test('sendLaunch carries harness_model without a provider for Claude Code and Codex', () => {
    const { conn, lastSent } = launchStack();
    // Decrypt each frame once because decryption advances the session nonce.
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
    expect('harness_model' in send('/p', false, 'codex', '', false)).toBe(false);
    conn.dispose();
  });
});
