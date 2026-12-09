import { afterEach, expect, test, vi } from 'vitest';
import {
  diagnosticsMessage, DIAG_PHONE_BUFFER_BYTES, DIAG_PIECE_INTERVAL_MS, DIAG_RECORDING_MS, Recorder, type StoredDiagnostics,
} from '../../src/diagnostics/recorder.js';
import { DIAG, DIAG_PIECE_FRAME_BYTES, type DiagPiece } from '../../src/diagnostics/schema.js';
import { encodeClient } from '../../src/wire.js';

const recording = '1'.repeat(32);
const makeEvent = (text: string) => DIAG.focus({ t: 0, field: 'data-chat', change: 'lost', text });

function rig(saved: StoredDiagnostics | null = null, pieceBytes?: number, bufferBytes?: number) {
  vi.useFakeTimers({ now: 1000 });
  let stored = saved;
  let wallShift = 0;
  const sent: DiagPiece[] = [];
  const detach = vi.fn();
  const attach = vi.fn(() => detach);
  const deps = {
    now: () => Date.now() + wallShift,
    clock: () => Date.now(),
    send: vi.fn((piece: DiagPiece) => { sent.push(piece); return true; }),
    load: async () => stored,
    save: async (value: StoredDiagnostics | null) => { stored = value; },
    later: (ms: number, fn: () => void) => {
      const timer = setTimeout(fn, ms);
      return () => clearTimeout(timer);
    },
    randomHex32: () => recording,
    attach,
  };
  return {
    recorder: new Recorder(deps, pieceBytes, bufferBytes), deps, sent, attach, detach,
    stored: () => stored, jumpWall: (ms: number) => { wallShift += ms; },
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
  recorder.resumed();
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
  expect(sent).toHaveLength(1);
  const first = sent[0]!;
  expect(first.piece).toBeGreaterThan(0);
  const oldest = first.events[0];
  expect(oldest?.kind).toBe('focus');
  const firstIndex = oldest?.kind === 'focus' ? Number(oldest.text?.split(':')[0]) : NaN;
  expect(firstIndex).toBeGreaterThan(0);
  expect(first.dropped).toEqual({ events: firstIndex, pieces: first.piece });
});

test('after_reconnect_the_backlog_drains_one_piece_per_interval', async () => {
  const { recorder, sent } = rig(null, 2048, 6144);
  await recorder.setOn(true);
  for (const word of ['first', 'second', 'third']) {
    recorder.record(makeEvent(word));
    vi.advanceTimersByTime(DIAG_PIECE_INTERVAL_MS);
  }
  recorder.linkUp();
  expect(sent).toHaveLength(0);
  vi.advanceTimersByTime(DIAG_PIECE_INTERVAL_MS);
  expect(sent).toMatchObject([{ piece: 0, events: [{ text: 'first' }] }]);
  vi.advanceTimersByTime(DIAG_PIECE_INTERVAL_MS);
  expect(sent).toMatchObject([
    { piece: 0, events: [{ text: 'first' }] },
    { piece: 1, events: [{ text: 'second' }, { text: 'third' }] },
  ]);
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
