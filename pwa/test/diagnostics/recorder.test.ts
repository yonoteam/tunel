import { afterEach, expect, test, vi } from 'vitest';
import {
  diagnosticsMessage, DIAG_PHONE_BUFFER_BYTES, DIAG_PIECE_INTERVAL_MS, DIAG_RECORDING_MS, DIAG_RESUME_READ_MS, Recorder,
  type StoredDiagnostics,
} from '../../src/diagnostics/recorder.js';
import { DIAG, DIAG_PIECE_FRAME_BYTES, type DiagPiece } from '../../src/diagnostics/schema.js';
import { encodeClient } from '../../src/wire.js';

const recording = '1'.repeat(32);
const makeEvent = (text: string) => DIAG.focus({ t: 0, field: 'data-chat', change: 'lost', text });

function rig(saved: StoredDiagnostics | null = null, pieceBytes?: number, bufferBytes?: number) {
  vi.useFakeTimers({ now: 1000 });
  let stored = saved;
  let held: Promise<void> | undefined;
  let wallShift = 0;
  const sent: DiagPiece[] = [];
  const detach = vi.fn();
  const attach = vi.fn(() => detach);
  const deps = {
    now: () => Date.now() + wallShift,
    clock: () => Date.now(),
    send: vi.fn((piece: DiagPiece) => { sent.push(piece); return true; }),
    load: async () => stored,
    save: async (value: StoredDiagnostics | null) => { await held; stored = value; },
    later: (ms: number, fn: () => void) => {
      const timer = setTimeout(fn, ms);
      return () => clearTimeout(timer);
    },
    randomHex32: vi.fn(() => recording),
    attach,
  };
  return {
    recorder: new Recorder(deps, pieceBytes, bufferBytes), deps, sent, attach, detach,
    stored: () => stored, jumpWall: (ms: number) => { wallShift += ms; },
    /** Hold every later save until the returned function is called. */
    holdSaves: () => {
      let release!: () => void;
      held = new Promise((resolve) => { release = resolve; });
      return release;
    },
  };
}

afterEach(() => vi.useRealTimers());

test('pieces_are_numbered_within_a_segment_and_each_boot_is_a_new_segment', async () => {
  const { recorder, deps, sent } = rig();
  recorder.linkUp();
  await recorder.setOn(true);
  for (const text of ['one', 'two']) {
    recorder.record(makeEvent(text));
    vi.advanceTimersByTime(DIAG_PIECE_INTERVAL_MS);
  }
  const reloaded = new Recorder(deps);
  reloaded.linkUp();
  await reloaded.boot();
  vi.advanceTimersByTime(75);
  reloaded.record(makeEvent('reloaded'));
  vi.advanceTimersByTime(DIAG_PIECE_INTERVAL_MS);
  expect(sent.map((piece) => [piece.recording, piece.segment, piece.piece, piece.events[0]?.t])).toEqual([
    [recording, 0, 0, 0], [recording, 0, 1, DIAG_PIECE_INTERVAL_MS], [recording, 1, 0, 75],
  ]);
});

test('a_restored_page_continues_its_segment', async () => {
  const { recorder, sent, stored, attach } = rig({ recording, until: 30_000, nextSegment: 4 });
  recorder.linkUp();
  await recorder.boot();
  recorder.record(makeEvent('before pagehide'));
  vi.advanceTimersByTime(DIAG_PIECE_INTERVAL_MS);
  await recorder.resumed();
  recorder.record(makeEvent('after pageshow'));
  vi.advanceTimersByTime(DIAG_PIECE_INTERVAL_MS);
  expect(sent.map((piece) => [piece.segment, piece.piece])).toEqual([[4, 0], [4, 1]]);
  expect(attach).toHaveBeenCalledTimes(1);
  expect(stored()?.nextSegment).toBe(5);
});

test('a_piece_is_sent_every_interval_or_when_it_nears_the_frame_bound', async () => {
  const maxBytes = 2048;
  const { recorder, sent } = rig(null, maxBytes);
  recorder.linkUp();
  await recorder.setOn(true);
  const multilingual = 'é🚀\\\n\u0000'.repeat(90);
  recorder.record(makeEvent(multilingual));
  recorder.record(makeEvent(multilingual));
  expect(sent).toHaveLength(0);
  vi.advanceTimersByTime(0);
  expect(sent).toHaveLength(1);
  vi.advanceTimersByTime(DIAG_PIECE_INTERVAL_MS);
  expect(sent).toHaveLength(2);
  for (const piece of sent) {
    expect(piece.events).toHaveLength(1);
    expect(encodeClient(diagnosticsMessage(piece, Date.now())).byteLength).toBeLessThanOrEqual(maxBytes);
  }
});

// Mutation: count an array or an object as a scalar again.
test('a_piece_full_of_layout_samples_encodes_within_the_frame_bound', async () => {
  const { recorder, sent } = rig();
  recorder.linkUp();
  await recorder.setOn(true);
  const layout = DIAG.layout({
    t: 0, moment: 'settled', layout_w: 393, layout_h: 793, vv_h: 396, vv_top: 0, vv_scale_pct: 100,
    screen: 'file-edit', file_kind: 'tex', column: [0, -10_000_000, 393, 10_000_000],
    header: [0, -10_000_000, 393, 10_000_000], back: [-10_000_000, -10_000_000, 60, 40], back_hit: true,
    field: { name: 'data-rename-input', rect: [-10_000_000, -10_000_000, 10_000_000, 10_000_000],
      clip: [-10_000_000, -10_000_000, 10_000_000, 10_000_000] },
    sheet: [-10_000_000, -10_000_000, 10_000_000, 10_000_000], column_scroll: -10_000_000, scroll_y: -10_000_000,
  });
  for (let i = 0; i < 400; i++) recorder.record(layout);
  vi.advanceTimersByTime(DIAG_PIECE_INTERVAL_MS);
  expect(sent.length).toBeGreaterThan(1);
  for (const piece of sent) {
    expect(encodeClient(diagnosticsMessage(piece, Date.now())).byteLength).toBeLessThanOrEqual(DIAG_PIECE_FRAME_BYTES);
  }
});

test('while_the_link_is_down_held_bytes_never_pass_the_bound', async () => {
  const { recorder, sent } = rig(null, 2048, 6144);
  await recorder.setOn(true);
  for (let i = 0; i < 30; i++) {
    recorder.record(makeEvent(`${i}:${'x'.repeat(i % 2 === 0 ? 100 : 1500)}`));
    expect(recorder.bufferedBytes).toBeLessThanOrEqual(6144);
  }
  expect(sent).toHaveLength(0);
  recorder.linkUp();
  vi.advanceTimersByTime(DIAG_PIECE_INTERVAL_MS);
  expect(sent.length).toBeGreaterThan(0);
  const first = sent[0]!;
  expect(first.piece).toBeGreaterThan(0);
  const oldest = first.events[0];
  expect(oldest?.kind).toBe('focus');
  const firstIndex = oldest?.kind === 'focus' ? Number(oldest.text?.split(':')[0]) : NaN;
  expect(firstIndex).toBeGreaterThan(0);
  expect(first.dropped).toEqual({ events: firstIndex, pieces: first.piece });
});

/** Each fills more than half of a 2048-byte piece, so the next one seals it. */
const big = (word: string) => makeEvent(`${word}:${'x'.repeat(1200)}`);
const words = (piece: DiagPiece) => piece.events.map((event) => (event.kind === 'focus'
  ? event.text?.split(':')[0] : event.kind === 'lifecycle' ? event.change : event.kind));

// Mutation: send one piece per tick.
test('three sealed pieces go out on one tick', async () => {
  const { recorder, sent } = rig(null, 2048, 16_384);
  await recorder.setOn(true);
  for (const word of ['first', 'second', 'third', 'fourth']) recorder.record(big(word));
  recorder.linkUp();
  expect(sent).toHaveLength(0);
  vi.advanceTimersByTime(DIAG_PIECE_INTERVAL_MS);
  expect(sent.map((piece) => [piece.piece, words(piece)])).toEqual([
    [0, ['first']], [1, ['second']], [2, ['third']],
  ]);
});

// A force-close after the app is hidden leaves no next tick to send on.
test('recording a hidden lifecycle event sends it and everything pending at once', async () => {
  const { recorder, sent } = rig(null, 2048, 16_384);
  await recorder.setOn(true);
  for (const word of ['first', 'second', 'third']) recorder.record(big(word));
  recorder.linkUp();
  recorder.record(DIAG.lifecycle({ t: 0, change: 'hidden' }));
  expect(sent.map((piece) => [piece.piece, words(piece)])).toEqual([
    [0, ['first']], [1, ['second']], [2, ['third', 'hidden']],
  ]);
  expect(recorder.bufferedBytes).toBe(0);
  recorder.record(DIAG.lifecycle({ t: 0, change: 'pagehide' }));
  expect(sent.map((piece) => [piece.piece, words(piece)]).at(-1)).toEqual([3, ['pagehide']]);
  expect(sent.some((piece) => piece.last)).toBe(false);
  expect(recorder.on).toBe(true);
});

test('an ordinary stop still ends with last: true', async () => {
  const { recorder, sent } = rig(null, 2048, 16_384);
  await recorder.setOn(true);
  for (const word of ['first', 'second', 'third']) recorder.record(big(word));
  recorder.linkUp();
  await recorder.setOn(false);
  expect(sent.map((piece) => [piece.piece, piece.last ?? false, words(piece)])).toEqual([
    [0, false, ['first']], [1, false, ['second']], [2, true, ['third']],
  ]);
});

/** Two app copies on one device share the stored recording, as two recorders on one store. */
async function twoCopies() {
  const r = rig(null, 2048, 6144);
  const other = new Recorder(r.deps, 2048, 6144);
  r.recorder.linkUp();
  other.linkUp();
  await r.recorder.setOn(true);
  await other.boot();
  expect(other.on).toBe(true);
  return { ...r, a: r.recorder, b: other };
}

// Mutations: skip the re-read; quiet stop through stop().
test('a copy whose recording was switched off elsewhere stops on resume, sends nothing and writes nothing', async () => {
  const { a, b, sent, stored } = await twoCopies();
  await a.setOn(false);
  expect(stored()).toBeNull();
  const fromA = sent.length;
  b.record(makeEvent('kept by the second copy'));
  await b.resumed();
  expect(b.on).toBe(false);
  vi.advanceTimersByTime(DIAG_PIECE_INTERVAL_MS);
  expect(sent).toHaveLength(fromA);
  expect(stored()).toBeNull();
  expect(b.bufferedBytes).toBe(0);
});

test('a copy whose stored recording is another id stops without erasing it', async () => {
  const { a, b, deps, sent, stored } = await twoCopies();
  await a.setOn(false);
  const newer = '2'.repeat(32);
  deps.randomHex32.mockReturnValueOnce(newer);
  await a.setOn(true);
  const before = stored();
  expect(before?.recording).toBe(newer);
  const fromA = sent.length;
  await b.resumed();
  expect(b.on).toBe(false);
  expect(a.on).toBe(true);
  expect(sent).toHaveLength(fromA);
  expect(stored()).toEqual(before);
});

// Mutation: re-read without awaiting the save.
test('a resume racing a new local start keeps recording', async () => {
  const { recorder, holdSaves, stored } = rig();
  const release = holdSaves();
  const started = recorder.setOn(true);
  const resumed = recorder.resumed();
  release();
  await Promise.all([started, resumed]);
  expect(recorder.on).toBe(true);
  expect(stored()?.recording).toBe(recording);
});

// Mutation: drop the check that this copy's own save succeeded.
test('a copy whose own save failed keeps recording on resume', async () => {
  const { recorder, deps, stored } = rig();
  deps.save = async () => { throw new Error('test storage failure'); };
  recorder.linkUp();
  await recorder.setOn(true);
  expect(stored()).toBeNull();
  await recorder.resumed();
  expect(recorder.on).toBe(true);
});

// Mutation: remove the hold on sends while a resume decides.
test('a tick during a resume sends nothing from a copy switched off elsewhere', async () => {
  const { a, b, sent } = await twoCopies();
  await a.setOn(false);
  const fromA = sent.length;
  b.record(makeEvent('kept by the second copy'));
  vi.advanceTimersByTime(DIAG_PIECE_INTERVAL_MS - 1);
  const resumed = b.resumed();
  vi.advanceTimersByTime(1);
  await resumed;
  expect(b.on).toBe(false);
  expect(sent).toHaveLength(fromA);
});

// Mutation: do not send held pieces when the resume keeps recording.
test('a copy that keeps recording sends what a tick held during its resume', async () => {
  const { recorder, sent } = rig();
  recorder.linkUp();
  await recorder.setOn(true);
  recorder.record(makeEvent('held'));
  vi.advanceTimersByTime(DIAG_PIECE_INTERVAL_MS - 1);
  const resumed = recorder.resumed();
  vi.advanceTimersByTime(1);
  expect(sent).toEqual([]);
  await resumed;
  expect(recorder.on).toBe(true);
  expect(sent).toMatchObject([{ piece: 0, events: [{ text: 'held' }] }]);
});

// Mutation: no deadline on the resume's hold.
test('a resume whose storage read never answers keeps sending', async () => {
  const { recorder, deps, sent } = rig();
  recorder.linkUp();
  await recorder.setOn(true);
  deps.load = () => new Promise<never>(() => {});
  recorder.record(makeEvent('held'));
  vi.advanceTimersByTime(DIAG_PIECE_INTERVAL_MS - 1);
  void recorder.resumed();
  await vi.advanceTimersByTimeAsync(1);
  expect(sent).toEqual([]);
  await vi.advanceTimersByTimeAsync(DIAG_RESUME_READ_MS);
  expect(sent).toMatchObject([{ piece: 0, events: [{ text: 'held' }] }]);
  recorder.record(makeEvent('later'));
  await vi.advanceTimersByTimeAsync(DIAG_PIECE_INTERVAL_MS);
  expect(sent).toMatchObject([{ events: [{ text: 'held' }] }, { events: [{ text: 'later' }] }]);
  expect(recorder.on).toBe(true);
});

// Mutation: ignore an answer that comes after the deadline.
test('a late answer that the recording was switched off still stops the copy', async () => {
  const { recorder, deps, sent } = rig();
  recorder.linkUp();
  await recorder.setOn(true);
  let answer!: (value: StoredDiagnostics | null) => void;
  deps.load = () => new Promise((resolve) => { answer = resolve; });
  recorder.record(makeEvent('held'));
  vi.advanceTimersByTime(DIAG_PIECE_INTERVAL_MS - 1);
  const resumed = recorder.resumed();
  await vi.advanceTimersByTimeAsync(1);
  expect(sent).toEqual([]);
  await vi.advanceTimersByTimeAsync(DIAG_RESUME_READ_MS);
  expect(sent).toMatchObject([{ piece: 0, events: [{ text: 'held' }] }]);
  answer(null);
  await resumed;
  expect(recorder.on).toBe(false);
  recorder.record(makeEvent('after the stop'));
  await vi.advanceTimersByTimeAsync(2 * DIAG_PIECE_INTERVAL_MS);
  expect(sent).toHaveLength(1);
});

test('switching_off_after_an_outage_fits_the_admission_burst_and_preserves_last', async () => {
  const { recorder, sent } = rig();
  await recorder.setOn(true);
  for (let n = 0; n < 20; n++) {
    recorder.record(makeEvent(`offline ${n}`));
    vi.advanceTimersByTime(DIAG_PIECE_INTERVAL_MS);
  }
  // JSON escaping makes each input fill more than half of a piece.
  for (let n = 0; n < 12; n++) recorder.record(makeEvent('\n'.repeat(16_000)));
  recorder.record(makeEvent('last draft'));
  expect(sent).toHaveLength(0);
  recorder.linkUp();
  await recorder.setOn(false);

  expect(sent.length).toBeLessThanOrEqual(Math.ceil(DIAG_PHONE_BUFFER_BYTES / DIAG_PIECE_FRAME_BYTES) + 1);
  expect(sent.filter((piece) => piece.last)).toEqual([sent.at(-1)]);
  expect(sent.at(-1)?.events.at(-1)).toMatchObject({ text: 'last draft' });
  expect(sent[0]!.dropped.pieces).toBeGreaterThan(0);
});

test('the_switch_off_time_is_absolute_and_checked_on_boot_resume_and_in_the_foreground', async () => {
  const expired = rig({ recording, until: 999, nextSegment: 0 });
  await expired.recorder.boot();
  expect(expired.recorder.on).toBe(false);
  expect(expired.stored()).toBeNull();
  expect(expired.attach).not.toHaveBeenCalled();

  const background = rig();
  await background.recorder.setOn(true);
  background.jumpWall(DIAG_RECORDING_MS);
  background.recorder.resumed();
  expect(background.recorder.on).toBe(false);
  expect(background.detach).toHaveBeenCalledOnce();

  const foreground = rig();
  await foreground.recorder.setOn(true);
  vi.advanceTimersByTime(DIAG_RECORDING_MS - 1);
  expect(foreground.recorder.on).toBe(true);
  vi.advanceTimersByTime(1);
  expect(foreground.recorder.on).toBe(false);
  expect(foreground.detach).toHaveBeenCalledOnce();
});

test('switching_off_sends_the_buffer_then_detaches', async () => {
  const { recorder, deps, sent, detach, stored } = rig();
  recorder.linkUp();
  await recorder.setOn(true);
  recorder.record(makeEvent('final'));
  await recorder.setOn(false);
  expect(sent).toMatchObject([{ piece: 0, last: true, events: [{ text: 'final' }] }]);
  expect(detach).toHaveBeenCalledOnce();
  expect(deps.send.mock.invocationCallOrder[0]).toBeLessThan(detach.mock.invocationCallOrder[0]!);
  expect(stored()).toBeNull();
  recorder.record(makeEvent('after stop'));
  vi.advanceTimersByTime(DIAG_PIECE_INTERVAL_MS);
  expect(sent).toHaveLength(1);
});

test('nothing_is_attached_while_off', async () => {
  const { recorder, attach, sent } = rig();
  recorder.linkUp();
  await recorder.boot();
  recorder.record(makeEvent('off'));
  vi.advanceTimersByTime(DIAG_PIECE_INTERVAL_MS);
  expect(attach).not.toHaveBeenCalled();
  expect(recorder.bufferedBytes).toBe(0);
  expect(sent).toEqual([]);
});

test('a_throwing_record_never_reaches_its_caller', async () => {
  const { recorder } = rig();
  await recorder.setOn(true);
  const event = makeEvent('guard');
  Object.defineProperty(event, 'text', { get() { throw new Error('test observer failure'); } });
  expect(() => recorder.record(event)).not.toThrow();
  expect(recorder.bufferedBytes).toBe(0);
});

test('an_older_server_refusal_stops_sending_on_this_link_only', async () => {
  const { recorder, sent } = rig();
  recorder.linkUp();
  await recorder.setOn(true);
  recorder.record(makeEvent('before'));
  vi.advanceTimersByTime(DIAG_PIECE_INTERVAL_MS);
  recorder.refusedOnThisLink();
  expect(recorder.sending).toBe(false);
  recorder.record(makeEvent('after'));
  vi.advanceTimersByTime(DIAG_PIECE_INTERVAL_MS);
  expect(sent).toHaveLength(1);
  recorder.linkDown();
  recorder.linkUp();
  expect(recorder.sending).toBe(true);
  vi.advanceTimersByTime(DIAG_PIECE_INTERVAL_MS);
  expect(sent[1]?.events[0]).toMatchObject({ text: 'after' });
});
