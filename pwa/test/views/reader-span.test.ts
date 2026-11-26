import { describe, expect, it } from 'vitest';
import {
  admit, emptySpan, evict, markRefused, nextRefill, nextRequest, spanHi, spanLo,
} from '../../src/views/reader-span.js';
import { MAX_LOADED_WINDOWS, WINDOW_TARGET_BYTES } from '../../src/views/reader-limits.js';

const enc = new TextEncoder();
const w = (offset: number, text: string) => ({ offset, length: enc.encode(text).length, text });

describe('the span a reader holds', () => {
  it('asks for nothing until it is told where the reader is', () => {
    expect(nextRequest(emptySpan('m1', 'notes.md', 33932), null)).toBe(null);
  });

  it('asks for the byte after the last one it holds when the reader nears the bottom', () => {
    const s = admit(emptySpan('m1', 'notes.md', 33932), w(0, 'a'.repeat(9000)));
    expect(nextRequest(s, 'bottom')).toBe(9000);
  });

  it('asks for nothing at the end of the file', () => {
    const s = admit(emptySpan('m1', 'small.md', 10), w(0, 'a'.repeat(10)));
    expect(nextRequest(s, 'bottom')).toBe(null);
  });

  it('asks for nothing above the start of the file', () => {
    const s = admit(emptySpan('m1', 'f', 900), w(0, 'a'.repeat(300)));
    expect(nextRequest(s, 'top')).toBe(null);
  });

  it('appends a window that abuts the span', () => {
    let s = admit(emptySpan('m1', 'f', 20), w(0, 'aaaaaaaaaa'));
    s = admit(s, w(10, 'bbbbbbbbbb'));
    expect([spanLo(s), spanHi(s)]).toEqual([0, 20]);
    expect(s.windows).toHaveLength(2);
  });

  // A rail jump resets the span before an old append response may arrive.
  // Reject that response rather than splice unrelated text into the new span.
  it('discards a window that neither abuts the span nor extends the prefix', () => {
    let s = admit(emptySpan('m1', 'f', 100000), w(50000, 'x'.repeat(10)));
    s = admit(s, w(90000, 'y'.repeat(10)));
    expect(s.windows).toHaveLength(1);
    expect(s.windows[0]!.offset).toBe(50000);
  });

  it('trims an overlapping prepend in bytes, not in code units', () => {
    let s = admit(emptySpan('m1', 'f', 30), w(20, 'tail'));
    s = admit(s, w(0, 'é'.repeat(12)));       // The 24-byte response overlaps the current start by 4 bytes.
    expect(spanLo(s)).toBe(0);
    expect(spanHi(s)).toBe(24);
    expect(enc.encode(s.windows[0]!.text!).length).toBe(20);
  });

  // Keep `lo` above `WINDOW_TARGET_BYTES` to exercise prefix convergence
  // rather than only the clamp at zero.
  it('buffers a short prepend and asks from where the buffer ends', () => {
    const lo = 60000;
    let s = admit(emptySpan('m1', 'f', 200000), w(lo, 'b'.repeat(100)));
    expect(nextRequest(s, 'top')).toBe(lo - WINDOW_TARGET_BYTES);
    s = admit(s, w(lo - WINDOW_TARGET_BYTES, 'a'.repeat(500)));   // The short response still needs another request to reach the held span.
    expect(spanLo(s)).toBe(lo);                                    // Do not splice the prefix before it reaches the held span.
    expect(nextRequest(s, 'top')).toBe(lo - WINDOW_TARGET_BYTES + 500);
  });

  it('never asks for a negative offset', () => {
    // Wire offsets are unsigned `u64`. Test the zero clamp separately
    // from prefix convergence.
    const s = admit(emptySpan('m1', 'f', 40000), w(1000, 'b'.repeat(100)));
    expect(nextRequest(s, 'top')).toBe(0);
  });

  it('splices the prefix in when it finally reaches the span', () => {
    let s = admit(emptySpan('m1', 'f', 40000), w(1000, 'b'.repeat(100)));
    s = admit(s, w(0, 'a'.repeat(400)));
    s = admit(s, w(400, 'a'.repeat(600)));
    expect(spanLo(s)).toBe(0);
    expect(s.prefix).toHaveLength(0);
  });

  it('stops asking at an edge the server refused', () => {
    let s = admit(emptySpan('m1', 'f', 90000), w(0, 'a'.repeat(8192)));
    s = markRefused(s, 'bottom');
    expect(nextRequest(s, 'bottom')).toBe(null);
  });
});

describe('the cap on what stays in the DOM', () => {
  const filled = () => {
    let s = emptySpan('m1', 'big.js', 9000 * 60);
    for (let i = 0; i < MAX_LOADED_WINDOWS + 4; i++) {
      s = admit(s, { ...w(i * 9000, 'x'.repeat(9000)), height: 900 });
    }
    return s;
  };

  it('keeps at most MAX_LOADED_WINDOWS windows with text', () => {
    expect(evict(filled(), 'bottom').windows.filter((x) => x.text !== undefined))
      .toHaveLength(MAX_LOADED_WINDOWS);
  });

  // Removing an evicted window would shorten the document above the
  // viewport and shift the text being read. Retain its measured height.
  it('leaves an evicted window behind as a spacer of the height it had', () => {
    const after = evict(filled(), 'bottom');
    expect(after.windows).toHaveLength(MAX_LOADED_WINDOWS + 4);
    expect(after.windows[0]!.text).toBeUndefined();
    expect(after.windows[0]!.height).toBe(900);
  });

  it('evicts from the far end, not the end the reader is at', () => {
    const s = evict(filled(), 'top');
    expect(s.windows[0]!.text).toBeDefined();
    expect(s.windows[s.windows.length - 1]!.text).toBeUndefined();
  });

  // Spacers retain span positions. A missing head is refilled in place
  // rather than requested as a prepend before offset zero.
  it('has nothing above it to prepend once its head is a spacer', () => {
    const s = evict(filled(), 'bottom');
    expect(spanLo(s)).toBe(0);
    expect(nextRequest(s, 'top')).toBe(null);
  });

  it('names a spacer the reader has scrolled back into', () => {
    const s = evict(filled(), 'bottom');
    expect(nextRefill(s, [0, 9000])).toBe(0);
  });

  it('names nothing when every window on screen has its text', () => {
    const s = evict(filled(), 'bottom');
    const live = s.windows.filter((x) => x.text !== undefined)[0]!.offset;
    expect(nextRefill(s, [live])).toBe(null);
  });

  it('refills a spacer in place rather than discarding the answer', () => {
    let s = evict(filled(), 'bottom');
    s = admit(s, w(0, 'y'.repeat(9000)));
    expect(s.windows[0]!.text).toBeDefined();
    expect(s.windows).toHaveLength(MAX_LOADED_WINDOWS + 4);
  });
});
