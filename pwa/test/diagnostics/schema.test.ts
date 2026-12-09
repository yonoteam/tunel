import { readFileSync } from 'node:fs';
import { expect, test } from 'vitest';
import {
  DIAG, DIAG_GAP_MS, DIAG_MAX_PX, DIAG_MAX_STRING_BYTES, DIAG_MAX_T_MS,
  DIAG_OLDER_SERVER_REFUSAL, DIAG_PIECE_FRAME_BYTES, DIAG_SCHEMA, DIAG_WORDS,
  type DiagEvent, type DiagPiece,
} from '../../src/diagnostics/schema.js';

const { diagnostics } = JSON.parse(readFileSync(
  new URL('../../../crates/proto/tests/constants.json', import.meta.url), 'utf8',
));
const { exemplars, ...contract } = diagnostics;

test('limits_and_words_match_the_generated_constants', () => {
  expect({
    schema: DIAG_SCHEMA,
    gap_ms: DIAG_GAP_MS,
    max_px: DIAG_MAX_PX,
    max_string_bytes: DIAG_MAX_STRING_BYTES,
    max_t_ms: DIAG_MAX_T_MS,
    older_server_refusal: DIAG_OLDER_SERVER_REFUSAL,
    piece_frame_bytes: DIAG_PIECE_FRAME_BYTES,
    words: DIAG_WORDS,
  }).toEqual(contract);
});

test('each_constructor_builds_its_exemplar', () => {
  const { piece, ...events } = exemplars as Record<string, DiagEvent> & { piece: DiagPiece };
  expect(new Set(Object.values(events).map((event) => event.kind))).toEqual(new Set(Object.keys(DIAG)));
  for (const [name, exemplar] of Object.entries(events)) {
    const { kind, ...fields } = exemplar;
    // The Rust fixture selects the constructor dynamically.
    expect(Reflect.apply(DIAG[kind], undefined, [fields]), name).toEqual(exemplar);
  }
  expect(piece.schema).toBe(DIAG_SCHEMA);
});

function constructorTypecheck(): void {
  // @ts-expect-error The scroll constructor takes only its declared fields.
  DIAG.scroll({ t: 0, pane: 'resident', pane_no: 1, top: 0, height: 500, viewport: 300, extra: true });
}
