import { test, expect, describe } from 'vitest';
import { readFileSync } from 'node:fs';
import path from 'node:path';
import { sha256Hex, splitForUpload, fitsWithWorstCase, newUploadId, prepareSave } from '../src/upload.js';
import { EDIT_MAX_BYTES, WRITE_PART_FRAME_BYTES } from '../src/model/editor-limits.js';

const REPO = path.resolve(__dirname, '../..');
const constants = JSON.parse(readFileSync(path.join(REPO, 'crates/proto/tests/constants.json'), 'utf8'));
const bytes = (s: string) => new TextEncoder().encode(s).length;
/** A part fits when its UTF-8 size is within the budget. */
const within = (n: number) => (part: string) => bytes(part) <= n;

describe('splitForUpload', () => {
  test('an empty text is one empty part', () => {
    expect(splitForUpload('', () => true)).toEqual(['']);
  });

  test('CRLF text round-trips and every part fits', () => {
    const text = 'line one\r\nline two\r\n'.repeat(50);
    const parts = splitForUpload(text, within(37));
    expect(parts.join('')).toBe(text);
    expect(parts.length).toBeGreaterThan(1);
    for (const p of parts) { expect(p).not.toBe(''); expect(within(37)(p)).toBe(true); }
  });

  test('a four-byte character at every position near a cut is never split', () => {
    for (let pad = 0; pad < 12; pad += 1) {
      const text = `${'a'.repeat(pad)}😀${'b'.repeat(20)}😀😀${'c'.repeat(pad)}`;
      for (const budget of [4, 5, 7, 10]) {
        const parts = splitForUpload(text, within(budget));
        expect(parts.join('')).toBe(text);
        for (const p of parts) {
          expect(p).not.toBe('');
          expect(within(budget)(p)).toBe(true);
          // A lone surrogate would not survive a UTF-8 round trip.
          expect(new TextDecoder().decode(new TextEncoder().encode(p))).toBe(p);
        }
      }
    }
  });

  test('each part is the longest prefix that fits', () => {
    const text = 'x'.repeat(100);
    const parts = splitForUpload(text, within(30));
    expect(parts.map((p) => p.length)).toEqual([30, 30, 30, 10]);
  });

  test('a text of EDIT_MAX_BYTES ASCII round-trips', () => {
    const text = 'abcdefghi\n'.repeat(EDIT_MAX_BYTES / 10 + 1).slice(0, EDIT_MAX_BYTES);
    expect(bytes(text)).toBe(EDIT_MAX_BYTES);
    const parts = splitForUpload(text, within(40 * 1024));
    expect(parts.join('')).toBe(text);
    for (const p of parts) expect(within(40 * 1024)(p)).toBe(true);
  });

  test('a no-fit fallback takes one UTF-16 unit of BMP text and two for a pair', () => {
    expect(splitForUpload('abc', () => false)).toEqual(['a', 'b', 'c']);
  });

  test('a count crossing a digit boundary does not break the fit, measured worst case', () => {
    // A measure like a frame: text plus the digits of part and parts.
    const measure = (p: { part: number; parts: number; text: string }) =>
      p.text.length + String(p.part).length + String(p.parts).length <= 20;
    const text = 'z'.repeat(200);
    const parts = splitForUpload(text, fitsWithWorstCase(measure, {}));
    expect(parts.length).toBeGreaterThan(9);
    parts.forEach((t, i) => expect(measure({ part: i, parts: parts.length, text: t })).toBe(true));
    // Measured naively with one digit, the same parts would not all fit once there are ten.
    const naive = splitForUpload(text, (t) => measure({ part: 0, parts: 1, text: t }));
    expect(naive.some((t, i) => !measure({ part: i, parts: naive.length, text: t }))).toBe(true);
  });

  test('one character that cannot fit still goes out alone, whole', () => {
    expect(splitForUpload('😀a', () => false)).toEqual(['😀', 'a']);
  });
});

describe('hashing and ids', () => {
  test('sha256Hex hashes UTF-8', () => {
    expect(sha256Hex('')).toBe('e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855');
    expect(sha256Hex('é')).toBe('4a99557e4033c3539de2eb65472017cad5f9557f7a0625a09f1c3f6e2ba69c4c');
  });

  test('upload ids are 32 lower-case hex characters and differ', () => {
    const a = newUploadId();
    expect(a).toMatch(/^[0-9a-f]{32}$/);
    expect(newUploadId()).not.toBe(a);
  });

  test('prepareSave carries the text, its hash, an id and the parts', () => {
    const s = prepareSave('hello', within(2));
    expect(s.text).toBe('hello');
    expect(s.textSha256).toBe(sha256Hex('hello'));
    expect(s.uploadId).toMatch(/^[0-9a-f]{32}$/);
    expect(s.parts).toEqual(['he', 'll', 'o']);
  });
});

describe('mirrored limits', () => {
  test('the limits match crates/proto/src/write.rs', () => {
    expect([EDIT_MAX_BYTES, WRITE_PART_FRAME_BYTES])
      .toEqual([constants.edit_max_bytes, constants.write_part_frame_bytes]);
    expect([EDIT_MAX_BYTES, WRITE_PART_FRAME_BYTES]).toEqual([4 * 1024 * 1024, 48 * 1024]);
  });
});
