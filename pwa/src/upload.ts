/** Helpers that prepare a save: hashing, splitting and upload ids. They live
 * outside `model/` because they use randomness and a hash library. */
import { sha256 } from '@vendor/@noble/hashes/sha2.js';
import { bytesToHex } from '@vendor/@noble/hashes/utils.js';
import { EDIT_MAX_BYTES, WRITE_PART_FRAME_BYTES } from './model/editor-limits.js';
import type { PreparedSave } from './model/editor-save.js';

/** The SHA-256 of the text's UTF-8 bytes, as lower-case hex. */
export function sha256Hex(text: string): string {
  return bytesToHex(sha256(new TextEncoder().encode(text)));
}

/** Cut the text into parts that each `fits`, only between code points so a
 * surrogate pair is never split. Each part is the longest prefix that fits.
 * An empty text is one empty part. A single code point that does not fit
 * still goes out alone, so the caller's check decides what happens to it.
 * `fits` measures a frame of at most `WRITE_PART_FRAME_BYTES`. A UTF-16
 * unit is at least one UTF-8 byte, so a part longer than that many units
 * never fits and is never measured: measuring the whole remainder of a
 * large file before every part froze the phone. */
export function splitForUpload(text: string, fits: (part: string) => boolean): string[] {
  if (text === '') return [''];
  const parts: string[] = [];
  let start = 0;
  while (start < text.length) {
    const longest = text.length - start <= WRITE_PART_FRAME_BYTES;
    if (longest && fits(text.slice(start))) { parts.push(text.slice(start)); break; }
    // The whole remainder does not fit. Grow a known fit geometrically, then
    // bisect, so a large text costs few checks of a part's frame.
    let lo = start;
    let hi = longest ? text.length : alignedEnd(text, start + WRITE_PART_FRAME_BYTES + 1);
    for (let step = 1024; lo + step < hi;) {
      const end = alignedEnd(text, lo + step);
      if (end <= lo) break;
      if (fits(text.slice(start, end))) { lo = end; step *= 2; } else { hi = end; break; }
    }
    while (hi - lo > 1) {
      const mid = alignedEnd(text, lo + Math.floor((hi - lo) / 2));
      if (mid <= lo || mid >= hi) break;
      if (fits(text.slice(start, mid))) lo = mid; else hi = mid;
    }
    if (lo === start) lo = start + (isPair(text, start) ? 2 : 1);
    parts.push(text.slice(start, lo));
    start = lo;
  }
  return parts;
}

function isPair(text: string, at: number): boolean {
  const hi = text.charCodeAt(at);
  const lo = text.charCodeAt(at + 1);
  return hi >= 0xd800 && hi <= 0xdbff && lo >= 0xdc00 && lo <= 0xdfff;
}

/** Move an end index back so it does not fall between a surrogate pair. */
function alignedEnd(text: string, end: number): number {
  if (end <= 0 || end >= text.length) return Math.min(end, text.length);
  const before = text.charCodeAt(end - 1);
  const after = text.charCodeAt(end);
  const splitsPair = before >= 0xd800 && before <= 0xdbff && after >= 0xdc00 && after <= 0xdfff;
  return splitsPair ? end - 1 : end;
}

/** A fresh upload id: 16 random bytes as hex. */
export function newUploadId(): string {
  return bytesToHex(crypto.getRandomValues(new Uint8Array(16)));
}

export function prepareSave(text: string, fits: (part: string) => boolean): PreparedSave {
  return { text, textSha256: sha256Hex(text), uploadId: newUploadId(), parts: splitForUpload(text, fits) };
}

/** The frame size depends on the digits of `part` and `parts`, which sit in
 * the signed payload. A part is never shorter than one byte, so no save has
 * more parts than `EDIT_MAX_BYTES`. Measuring with that number for both
 * makes a part that fit at measurement fit when it is sent. */
export const WORST_CASE_PART_NUMBER = EDIT_MAX_BYTES;

/** Build the `fits` check for `splitForUpload` from a frame measure such as
 * `conn.writeFits`, always using the worst-case part numbers. */
export function fitsWithWorstCase<B extends object>(
  measure: (p: B & { part: number; parts: number; text: string }) => boolean,
  base: B,
): (part: string) => boolean {
  return (text) => measure({ ...base, part: WORST_CASE_PART_NUMBER, parts: WORST_CASE_PART_NUMBER, text });
}
