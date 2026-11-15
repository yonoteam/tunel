import { readFileSync, readdirSync } from 'node:fs';
import { createHash } from 'node:crypto';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { describe, expect, it } from 'vitest';
import { parseActivity, parserFor, type Parsed } from '../src/frame-body.js';
import {
  RECORD_TYPES,
  REFUSAL_REASONS,
  REFUSED_COMMANDS,
  TUNEL_SUBTYPES,
  toTraceItems,
  type TraceItem,
} from '../src/trace.js';
import { rootInnerString, ROOT_INNER_ACTION } from '../src/deploy-identity.js';
import { APP_REFUSAL_SENTENCE, commandWord, refusalReason } from '../src/model/refusals.js';
import { FOUND_REFUSAL } from '../src/model/found-words.js';
import { FOUND_TRANSCRIPT_REFUSALS } from '../src/model/types.js';
import { LAUNCH_REFUSAL_SENTENCE } from '../src/model/launch-outcome.js';
import { KNOWN_INDEPENDENT_STATES, KNOWN_NATIVE_STATES, isKnownLifecycleWord } from '../src/model/lifecycle-facts.js';

/**
 * The TypeScript half of the conformance gate.
 *
 * Rust is the source of truth for this protocol and generates the vectors
 * under `crates/proto/tests/vectors/`; a Rust test measures its own side of
 * every case against its own parsers. Nothing there can measure this side.
 * Each `ts` verdict in a checked-in file is a *claim about this language* —
 * and a claim nobody runs is prose, which is what the vectors exist to
 * replace. This suite runs the app's real validators over those files and
 * fails on any disagreement.
 *
 * The format is documented once, in `crates/proto/tests/vectors/README.md`,
 * and that document is the contract. The four rules it puts on a reader are
 * the four things this file does:
 *
 *   1. fail on a shape it has no validator for, in a suite that declares this
 *      side — that is how a new type in Rust becomes visible here rather than
 *      quietly unmeasured;
 *   2. skip a suite that does not declare this side, since there is nothing to
 *      say about it;
 *   3. fail on a `format` it does not know, so a reader breaks loudly rather
 *      than misreading;
 *   4. feed a `text` subject verbatim.
 *
 * **The sides are allowed to disagree, and flattening that would be the
 * defect.** `parseHeartbeat` cannot fail, deliberately: what proves the kill
 * switch is still there is that the beat arrived, not what it said, so a
 * reader that refused one would take the "kill switch may be down" warning
 * down with it and nothing on screen would go red. `Heartbeat.t` is required
 * in Rust all the same, because a writer that omits it is broken. Every such
 * disagreement is declared in the suite's `asymmetries`, and this file
 * *measures* each declaration rather than trusting it — a declared asymmetry
 * no case exhibits is a stale entry, and an undeclared one turns the parity
 * check red.
 *
 * This measures agreement. It adds no enforcement: `frame-body.ts` is not the
 * security boundary — `tunneld/src/session.rs` is — and nothing here changes
 * what the app does with a frame.
 */

/** The one format this reader knows. Bumped in the generator when a reader
 *  would have to change; a file carrying anything else is refused rather than
 *  guessed at. */
const FORMAT = 'tunel-vectors/1';

/** The side this reader speaks for. A suite that does not list it is skipped. */
const SIDE = 'ts';

/** The vectors live in the Rust tree because Rust writes them; this reader
 *  globs one `.json` level under each generator's directory and never
 *  hardcodes the file list, so a directory a second generator adds is picked
 *  up rather than ignored. */
const ROOT = fileURLToPath(new URL('../../crates/proto/tests/vectors/', import.meta.url));

it('finished_generation_matches_the_shared_vector', () => {
  const vector = JSON.parse(readFileSync(new URL('../../crates/proto/tests/fixtures/finished-generation.json', import.meta.url), 'utf8'));
  const tuples = vector.rows.map((r: { id: string; native_state: string; native_generation: number }) =>
    [r.id, r.native_state, r.native_generation]).sort((a: (string | number)[], b: (string | number)[]) =>
    a[0]! < b[0]! ? -1 : a[0]! > b[0]! ? 1 : 0);
  const encoding = JSON.stringify(tuples);
  expect(encoding).toBe(vector.encoding);
  expect(createHash('sha256').update(encoding).digest('hex').slice(0, 32)).toBe(vector.finished_generation);
  const parsed = parseActivity({ models: [{ id: 'owner', state: 'running', last_activity: 1, finished_generation: vector.finished_generation }] });
  expect(parsed.ok).toBe(true);
  if (parsed.ok) expect(parsed.value.models[0]).toHaveProperty('finishedGeneration', vector.finished_generation);
});

type Outcome = 'accept' | 'reject';

interface Verdict {
  outcome: Outcome;
  /** The refusing side's own closed vocabulary. This side has no such
   *  vocabulary — its parsers return a sentence — so it is read past, exactly
   *  as the format says a reader without the concept should. */
  fault?: string;
}

interface Mutation {
  op: string;
  path?: string;
  what?: string;
}

interface Case {
  id: string;
  shape: string;
  from?: string;
  mutation?: Mutation;
  note?: string;
  input: { json?: unknown; text?: string };
  verdict: Record<string, Verdict | undefined>;
}

interface Asymmetry {
  shape: string;
  /** Where the disagreement is, in one of three forms: a JSON pointer into the
   *  shape, a pointer ending in `/*` for that pointer and everything below it,
   *  or `*` for the whole shape. See `pathCovers`. */
  path: string;
  rejected_by: string[];
  accepted_by: string[];
  why: string;
}

interface Suite {
  format: string;
  suite: string;
  generator: string;
  surface: string;
  subject: string;
  signed: boolean;
  unknown_fields: string;
  sides: string[];
  asymmetries: Asymmetry[];
  shapes: Record<string, { kinds: string[]; note?: string }>;
  cases: Case[];
}

interface Found {
  /** `<generator dir>/<file>`, which is how a failure names the file. */
  file: string;
  suite: Suite;
}

/** Every suite on disk, found by walking the directories rather than by
 *  consulting a list. There is no index and deliberately so: a generator in
 *  another crate adds a directory and touches nothing that already exists, and
 *  a reader that held its own list would go on passing while the new one sat
 *  unread. */
function discover(): Found[] {
  const found: Found[] = [];
  for (const dir of readdirSync(ROOT, { withFileTypes: true })) {
    if (!dir.isDirectory()) continue;
    for (const name of readdirSync(join(ROOT, dir.name)).sort()) {
      if (!name.endsWith('.json')) continue;
      const file = `${dir.name}/${name}`;
      found.push({ file, suite: JSON.parse(readFileSync(join(ROOT, file), 'utf8')) as Suite });
    }
  }
  return found.sort((a, b) => a.file.localeCompare(b.file));
}

const all = discover();
/** Rule 3 before rule 2: a file whose format this reader does not know is not
 *  inspected for a side, because deciding it has nothing to say about us would
 *  be a reading of exactly the bytes we cannot read. */
const legible = all.filter((f) => f.suite.format === FORMAT);
const mine = legible.filter((f) => f.suite.sides.includes(SIDE));

/** The kinds `frame-body.ts` claims a validator for, transcribed from its own
 *  `PARSERS` table. Held equal to the set the vectors exercise, in both
 *  directions: a kind the protocol gains is unmeasured here until somebody
 *  adds it, and a validator that loses its vectors stops being checked. Either
 *  way the answer is a red gate rather than a quiet hole. */
const VALIDATED_KINDS = [
  'app_ready',
  'app_refused',
  'approval_ack',
  'cancel_native_ack',
  'chat_ack',
  'deploy_card',
  'deploy_fingerprint',
  'deploy_result',
  'dictation_failed',
  'dictation_final',
  'dictation_partial',
  'dictation_ready',
  'device_list',
  'file_listing',
  'file_window',
  'finished_children_answer',
  'forget_ack',
  'forget_many_ack',
  'found_transcript',
  'heartbeat',
  'launch_ack',
  'launch_models_answer',
  'listing',
  'models',
  'notify_state',
  'preview_ready',
  'refused',
  'rename_refused',
  'request_refused',
  'resident_exited',
  'resolve_paths_answer',
  'resume_ack',
  'revoke_ack',
  'root_card',
  'root_result',
  'stop_ack',
  'usage_limits',
];

/** The trace body vocabulary, which is the largest surface here and the one no
 *  frame kind identifies.
 *
 *  Every one of these rides a `trace` frame and is told apart by `type` and
 *  `subtype` *inside* the body, so `kinds` is empty on all of them and the
 *  route above cannot reach them — which is how the biggest hand-mirrored
 *  surface in the system came to be checked by nobody.
 *
 *  **What "reject" means here is different, and the difference is deliberate.**
 *  `toTraceItems` cannot fail: an unrecognised record falls to a `raw` line,
 *  visible and complete, and that is the design rather than its fallback — a
 *  later harness may invent a shape and the operator must still be able to read
 *  what it said. So a refusal on this side is not an exception, it is *the app
 *  declining to draw the record as the shape it claims*, and that is what these
 *  readers measure: the real dispatch in `trace.ts`, reached the way the app
 *  reaches it, asked which row it produced.
 *
 *  Nothing here re-implements a check. A reader that parsed the body itself
 *  would be a third hand-written mirror of the protocol, which is what these
 *  vectors exist to delete. */
type ShapeReader = (body: unknown) => Parsed<unknown>;

/** The raw line, at either depth it can appear: an imported record wraps the
 *  ordinary item its words turned into, so an imported record the app could not
 *  read is an `imported` holding a `raw` — which reads as accepted to anything
 *  that only looks at the outermost kind. */
const fellToRaw = (item: TraceItem): boolean =>
  item.kind === 'raw' || (item.kind === 'imported' && item.item.kind === 'raw');

/** A shape read by asking the app what row the record drew.
 *
 *  `place` is for a shape that is not a whole record: a card is a member of an
 *  approval request and is validated where it rides, so it is measured there
 *  rather than by exporting the card validator and calling it somewhere no
 *  record ever goes. */
function readsAs(kind: TraceItem['kind'], place: (body: unknown) => unknown = (b) => b): ShapeReader {
  return (body) => {
    const items = toTraceItems(place(body));
    // Neither verdict, and the reason this throws rather than returning one: a
    // record that drew *nothing* refuses and falls to the raw line
    // indistinguishably as far as an outcome word goes, and they are opposite
    // outcomes on a screen. The raw arm exists so that a record this build
    // cannot place is still readable; a record that vanishes from a view whose
    // whole job is to be complete is the failure it was built against.
    if (items.length === 0) {
      throw new Error(
        `a record of shape \`${kind}\` drew no row at all: ${JSON.stringify(body)}. An ` +
          `unrecognised record must fall to a raw line rather than disappear.`,
      );
    }
    const wrong = items.find((i) => fellToRaw(i) || i.kind !== kind);
    return wrong
      ? { ok: false, reason: `drawn as \`${wrong.kind}\` rather than \`${kind}\`` }
      : { ok: true, value: items };
  };
}

/** Everything an approval request carries except the card, so that the card is
 *  the only thing a case varies. Held to the shape `request_record`
 *  (`crates/tunel-cp/src/daemon/approvals.rs`) writes: if this drifts from it
 *  every case in the card suite refuses at once, exemplars included, which is a
 *  loud failure rather than a quiet one. */
const REQUEST_AROUND_A_CARD = {
  type: 'tunel',
  subtype: 'approval_request',
  request_id: 'req-1',
  tool_name: 'Bash',
  display_name: 'Bash',
  suggestions: [],
};

/** `proto::update::DEPLOY_INNER_ACTION` — mirrored here rather than imported,
 *  because the whole point of `deployInnerString` below is that it is built
 *  *independently* on each side of the link; see `crates/proto/src/
 *  update.rs`'s doc comment on `deploy_inner_string` for why the two sides
 *  cannot share code and must instead be held to the same bytes by this
 *  suite. */
const DEPLOY_INNER_ACTION = 'tunel.deploy.inner/1';

/** This app's own reconstruction of `proto::update::deploy_inner_string`'s
 *  canonical bytes — added later: before this, `deploy_inner.
 *  json` declared only the `rust` side, so nothing ever measured what a
 *  phone would actually have to build to sign a deploy approval.
 *
 *  `JSON.stringify` on a plain object literal preserves insertion order for
 *  string keys, so the field order written here -- `action, bundle_sha256,
 *  request_id, serial` -- is exactly the order `deploy_inner_string`'s own
 *  doc comment requires: alphabetical, because that is what `serde_json::
 *  Map` (a `BTreeMap` in this workspace) emits on the Rust side. A phone
 *  that assembled this object in a different field order would sign bytes
 *  that function never produces, and the updater's independent
 *  reconstruction would never match them.
 *
 *  This is a conformance-measurement reimplementation only. Product code
 *  that actually signs a deploy approval belongs to whichever task builds
 *  the phone's deploy-signing flow, and should reuse or replace this rather
 *  than duplicate it a third time. */
function deployInnerString(requestId: string, bundleSha256: string, serial: number): string {
  return JSON.stringify({
    action: DEPLOY_INNER_ACTION,
    bundle_sha256: bundleSha256,
    request_id: requestId,
    serial,
  });
}

/** Reads `deploy_inner`'s `text` subject: parses it as JSON, reconstructs the
 *  canonical bytes from its own embedded `(action, bundle_sha256, request_id,
 *  serial)`, and requires the reconstruction to equal the input *exactly* --
 *  the same measurement `crates/proto/tests/update_vectors.rs`'s own
 *  `deploy_inner_reconstructs` makes on the Rust side, so both languages are
 *  held to "is this really what `deployInnerString` produces", not merely
 *  "does this look like the right shape". The comparison is against `text`
 *  verbatim, never against a value parsed and re-emitted -- a signature
 *  covers bytes, not a value a reader may re-serialize differently, the same
 *  reasoning `artefact()` above states for every `text`-subject suite. */
const deployInnerReader: ShapeReader = (body) => {
  if (typeof body !== 'string') {
    return { ok: false, reason: 'deploy_inner input was not text' };
  }
  let value: unknown;
  try {
    value = JSON.parse(body);
  } catch {
    return { ok: false, reason: 'deploy_inner input was not valid JSON' };
  }
  if (typeof value !== 'object' || value === null || Array.isArray(value)) {
    return { ok: false, reason: 'deploy_inner input was not a JSON object' };
  }
  const obj = value as Record<string, unknown>;
  const { action, bundle_sha256: bundleSha256, request_id: requestId, serial } = obj;
  if (
    typeof action !== 'string' ||
    typeof bundleSha256 !== 'string' ||
    typeof requestId !== 'string' ||
    typeof serial !== 'number'
  ) {
    return { ok: false, reason: 'deploy_inner input is missing or mistypes a required field' };
  }
  // deploy_inner.json declares unknown_fields: "rejected" -- a field neither
  // side's construction emits is not part of what gets signed, the same
  // reasoning the outer signed actions are held to.
  if (Object.keys(obj).length !== 4) {
    return { ok: false, reason: 'deploy_inner input carries a field outside the signed four' };
  }
  if (action !== DEPLOY_INNER_ACTION) {
    return {
      ok: false,
      reason: `deploy_inner action was ${JSON.stringify(action)}, not ${JSON.stringify(DEPLOY_INNER_ACTION)}`,
    };
  }
  const reconstructed = deployInnerString(requestId, bundleSha256, serial);
  if (reconstructed !== body) {
    return { ok: false, reason: 'deploy_inner input does not equal its own canonical reconstruction' };
  }
  return { ok: true, value: obj };
};

/** Reads `root_inner`'s `text` subject through the app's own product
 *  builder, `rootInnerString` (`deploy-identity.ts`): the bytes the phone
 *  signs must be exactly these, so the measure is "does the product function,
 *  handed this text's own four values, write this text back", the same claim
 *  `root_inner_reconstructs` makes on the Rust side. The `awkward_characters`
 *  case is what holds `JSON.stringify` to `serde_json` on quotes,
 *  backslashes, controls, bidi and zero-width characters and an empty
 *  element. */
const rootInnerReader: ShapeReader = (body) => {
  if (typeof body !== 'string') return { ok: false, reason: 'root_inner input was not text' };
  let value: unknown;
  try {
    value = JSON.parse(body);
  } catch {
    return { ok: false, reason: 'root_inner input was not valid JSON' };
  }
  if (typeof value !== 'object' || value === null || Array.isArray(value)) {
    return { ok: false, reason: 'root_inner input was not a JSON object' };
  }
  const obj = value as Record<string, unknown>;
  const { action, argv, cwd, request_id: requestId } = obj;
  if (typeof action !== 'string' || typeof cwd !== 'string' || typeof requestId !== 'string'
    || !Array.isArray(argv) || !argv.every((a) => typeof a === 'string')) {
    return { ok: false, reason: 'root_inner input is missing or mistypes a required field' };
  }
  if (Object.keys(obj).length !== 4) return { ok: false, reason: 'root_inner input carries a field outside the signed four' };
  if (action !== ROOT_INNER_ACTION) return { ok: false, reason: `root_inner action was ${JSON.stringify(action)}` };
  if (rootInnerString(requestId, argv as string[], cwd) !== body) {
    return { ok: false, reason: 'root_inner input does not equal what rootInnerString writes' };
  }
  return { ok: true, value: obj };
};

const SHAPE_READERS: Record<string, ShapeReader> = {
  lifecycle_state_word: (body) => {
    if (typeof body !== 'object' || body === null || Array.isArray(body)) return { ok: false, reason: 'expected an object' };
    const value = body as Record<string, unknown>;
    if ((value.execution_kind !== 'independent' && value.execution_kind !== 'native') ||
      typeof value.state !== 'string' || value.state.length === 0) return { ok: false, reason: 'invalid lifecycle word' };
    return { ok: true, value };
  },
  marker: readsAs('lifecycle'),
  imported_record: readsAs('imported'),
  imported_boundary: readsAs('importedBoundary'),
  approval_card: readsAs('approval', (card) => ({ ...REQUEST_AROUND_A_CARD, card })),
  deploy_inner: deployInnerReader,
  root_inner: rootInnerReader,
};

/** Own-property only, the same rule `trace.ts` applies to every word off the
 *  wire: a suite declaring a shape called `toString` must find no reader, not a
 *  function off the prototype chain. */
function readerFor(shape: string): ShapeReader | undefined {
  return Object.prototype.hasOwnProperty.call(SHAPE_READERS, shape)
    ? SHAPE_READERS[shape]
    : undefined;
}

/** The validator this app reads a shape with: through the frame kinds the suite
 *  says carry it — the app's own kind table, not a second one written here that
 *  could drift from it — or, for a shape no frame kind identifies, through the
 *  registered trace reader above.
 *
 *  Throws rather than skipping. A shape with no validator is the signal the
 *  format exists to send, and swallowing it would make the whole set silently
 *  incomplete. */
function validatorFor(suite: Suite, shape: string): (body: unknown) => Parsed<unknown> {
  const kinds = suite.shapes[shape]?.kinds ?? [];
  const registered = readerFor(shape);
  if (registered && kinds.length > 0) {
    throw new Error(
      `${suite.suite}: the shape \`${shape}\` is reachable two ways — it names frame kind(s) ` +
        `${kinds.join(', ')} and is registered as a trace body — so there is no one answer ` +
        `to measure it with.`,
    );
  }
  if (registered) return registered;
  if (kinds.length === 0) {
    throw new Error(
      `${suite.suite}: the shape \`${shape}\` names no frame kind, so this reader ` +
        `cannot find a validator for it. A shape that is not a frame body needs one ` +
        `registered in this file before the suite may declare the \`${SIDE}\` side.`,
    );
  }
  const parsers = kinds.map((kind) => ({ kind, parser: parserFor(kind) }));
  const resolved = parsers.flatMap((p) => (p.parser ? [p.parser] : []));
  const missing = parsers.filter((p) => !p.parser).map((p) => p.kind);
  if (missing.length > 0) {
    throw new Error(
      `${suite.suite}: no validator in \`frame-body.ts\` for kind(s) ${missing.join(', ')} ` +
        `(shape \`${shape}\`). Rust declares this shape and this app reads it by casting.`,
    );
  }
  const [first, ...rest] = resolved;
  if (!first || rest.some((p) => p !== first)) {
    throw new Error(
      `${suite.suite}: the kinds carrying \`${shape}\` (${kinds.join(', ')}) resolve to ` +
        `different validators, so there is no one answer to measure the shape with.`,
    );
  }
  return first;
}

/** What a parser is handed. `json` — the value, which a reader may
 *  re-serialize. `text` — the string, verbatim: a signature covers bytes, and
 *  a key written twice survives in bytes and not in a value. */
function artefact(suite: Suite, c: Case): unknown {
  if (suite.subject === 'json') {
    if (!('json' in c.input)) throw new Error(`${c.id}: a json suite with no json input`);
    return c.input.json;
  }
  if (suite.subject === 'text') {
    if (typeof c.input.text !== 'string') throw new Error(`${c.id}: a text suite with no text input`);
    return c.input.text;
  }
  throw new Error(`${suite.suite}: unknown subject \`${suite.subject}\``);
}

function measure(suite: Suite, c: Case): Outcome {
  return validatorFor(suite, c.shape)(artefact(suite, c)).ok ? 'accept' : 'reject';
}

/** The path a case sits at, in the vocabulary the asymmetry table uses: a
 *  mutation's pointer, or `*` for an exemplar and for a fault about no field. */
function pathOf(c: Case): string {
  return c.mutation?.path ?? '*';
}

/** Whether a declaration's path covers a case's.
 *
 *  Three forms, and the generator writes the same three: `*` is the whole
 *  shape, a pointer ending in `/*` is that pointer and everything *below* it,
 *  and anything else is one exact pointer.
 *
 *  The prefix form exists because the derivation mints a case per member of
 *  every array — a device listing carrying three rows of seven fields derives
 *  dozens of paths that all argue the same thing — and a table with a line per
 *  path is a table nobody reads and nobody notices a gap in. It is strictly
 *  below the pointer it names: `/devices/*` reaches `/devices/0` and
 *  `/devices/0/name`, and leaves `/devices` itself outside, which matters
 *  because a body with no devices array is refused by both sides and a
 *  declaration claiming otherwise would excuse a divergence that does not
 *  happen. A pointer token cannot contain an unescaped `/` — the generator
 *  writes `~1` for one — so a path ending in `/*` is never a member literally
 *  called `*`. */
function pathCovers(declared: string, path: string): boolean {
  if (declared === '*') return true;
  if (declared.endsWith('/*')) {
    // `slice(0, -1)` keeps the trailing slash, which is what makes this
    // strictly below the pointer rather than including it.
    const below = declared.slice(0, -1);
    return path.startsWith(below);
  }
  return declared === path;
}

/** Whether a case is an instance of a declared asymmetry — the shape, the path,
 *  **and the direction**.
 *
 *  The direction is what makes `*` usable. `*` means the whole shape, so an
 *  entry carrying it matches every case of that shape; without the direction it
 *  would also excuse a disagreement running the other way, and a shape whose
 *  vocabulary genuinely diverges in one direction — a numeric subtype this app
 *  refuses and Rust reads — would have taken the check for every other
 *  divergence down with it. A `*` entry now blankets its shape only in the
 *  direction it argues for, which is why one is written only where the argument
 *  really is about the whole shape rather than about a field. */
function exhibits(a: Asymmetry, c: Case): boolean {
  return (
    c.shape === a.shape &&
    pathCovers(a.path, pathOf(c)) &&
    a.rejected_by.every((side) => c.verdict[side]?.outcome === 'reject') &&
    a.accepted_by.every((side) => c.verdict[side]?.outcome === 'accept')
  );
}

describe('conformance vectors', () => {
  it('finds checked-in suites, and at least one that declares this side', () => {
    // Without this the whole file is vacuous in the one way that would not
    // show: a glob that matches nothing, or a rename that drops `ts` from
    // every suite, leaves every loop below empty and every assertion true.
    expect(all.length, `no vector suites under ${ROOT}`).toBeGreaterThan(0);
    expect(
      mine.length,
      `no suite declares the \`${SIDE}\` side; found ${all.map((f) => f.file).join(', ')}`,
    ).toBeGreaterThan(0);
  });

  it('refuses a format it does not know rather than misreading it', () => {
    const strange = all.filter((f) => f.suite.format !== FORMAT);
    expect(
      strange.map((f) => `${f.file} declares format ${f.suite.format}`),
      `this reader knows ${FORMAT} only; a newer one needs this file updated`,
    ).toEqual([]);
  });

  it('measures every kind this app claims a validator for, and no kind it does not', () => {
    const covered = new Set<string>();
    for (const { suite } of mine) {
      for (const [shape, info] of Object.entries(suite.shapes)) {
        if (!suite.cases.some((c) => c.shape === shape)) continue;
        for (const kind of info.kinds) covered.add(kind);
      }
    }
    expect(
      [...covered].sort(),
      'the kinds the vectors exercise have moved apart from the kinds this app validates',
    ).toEqual([...VALIDATED_KINDS].sort());
    for (const kind of VALIDATED_KINDS) {
      expect(typeof parserFor(kind), `no validator for \`${kind}\``).toBe('function');
    }
  });

  it('exercises every trace body it registers a reader for, and registers none it cannot reach', () => {
    // The other half of rule 1. Rule 1 fails on a shape Rust adds and this file
    // cannot read; this fails on a reader here that no suite exercises — a
    // registration left behind by a renamed shape goes on looking like coverage
    // while measuring nothing at all.
    const exercised = new Set<string>();
    for (const { suite } of mine) {
      for (const shape of Object.keys(suite.shapes)) {
        if (!suite.cases.some((c) => c.shape === shape)) continue;
        if (readerFor(shape)) exercised.add(shape);
      }
    }
    expect(
      [...exercised].sort(),
      'the trace bodies this file claims to read and the trace bodies the vectors carry have ' +
        'moved apart',
    ).toEqual(Object.keys(SHAPE_READERS).sort());
  });

  it('knows every word the exemplars are minted under', () => {
    // The vocabulary check, said in the vocabulary itself rather than through
    // an outcome. The parity check below already goes red on a word this build
    // cannot place — an unknown one falls to the raw line and refuses — but it
    // reports a body, and this reports the word, which is the thing somebody
    // has to add. `RECORD_TYPES` and `TUNEL_SUBTYPES` are derived from
    // `trace.ts`'s own dispatch tables, so this cannot be satisfied by a list
    // kept in step by hand.
    const unknown: string[] = [];
    let walked = 0;
    for (const { file, suite } of mine) {
      // Exemplars only: a mutant is bytes nothing writes, and half of them
      // exist precisely to carry a word from the wrong namespace.
      for (const c of suite.cases.filter((x) => !x.mutation)) {
        const body = c.input.json;
        if (body === null || typeof body !== 'object') continue;
        const rec = body as Record<string, unknown>;
        if (typeof rec.type !== 'string') continue;
        walked += 1;
        if (!(RECORD_TYPES as readonly string[]).includes(rec.type)) {
          unknown.push(`${file}: ${c.id} is minted as \`${rec.type}\`, a record type with no reader`);
        }
        if (rec.type === 'tunel' && typeof rec.subtype === 'string') {
          if (!(TUNEL_SUBTYPES as readonly string[]).includes(rec.subtype)) {
            unknown.push(`${file}: ${c.id} is minted as \`${rec.subtype}\`, a subtype with no words`);
          }
        }
      }
    }
    expect(unknown).toEqual([]);
    expect(walked, 'no exemplar carried a record type, so this checked nothing').toBeGreaterThan(0);
  });

  it('knows every refusal word the exemplars are minted under, and mints every word it knows', () => {
    // The two closed sets in `crates/proto/src/link.rs`, and the reason this
    // is separate from the check above: a refusal's words are neither a
    // record type nor a subtype, so nothing in that walk reaches them — and
    // the `refused` frame body carries no `type` at all, so it is skipped
    // there outright. Four tables read these words on this side and every one
    // of them falls back rather than refuses, which is right in front of the
    // operator and useless as a gate: a word missing from one costs the
    // sentence and turns nothing red.
    //
    // Both directions. A word the vectors carry and this build has no
    // sentence for is a server ahead of the app; a word in a table that no
    // exemplar carries is a table ahead of the protocol, and each is drift
    // somebody has to fix.
    const unknown: string[] = [];
    const minted = { command: new Set<string>(), because: new Set<string>() };
    const tables = {
      command: { published: REFUSED_COMMANDS as readonly string[], sentence: commandWord },
      because: { published: REFUSAL_REASONS as readonly string[], sentence: refusalReason },
    };
    for (const { file, suite } of mine) {
      // Exemplars only, for the reason the walk above gives: half the mutants
      // exist to carry a word from the wrong namespace, and `empty` mints one
      // that is deliberately no word at all.
      for (const c of suite.cases.filter((x) => !x.mutation)) {
        const body = c.input.json;
        if (body === null || typeof body !== 'object') continue;
        const rec = body as Record<string, unknown>;
        for (const [field, table] of Object.entries(tables)) {
          const word = rec[field];
          if (typeof word !== 'string') continue;
          minted[field as keyof typeof minted].add(word);
          if (!table.published.includes(word)) {
            unknown.push(`${file}: ${c.id} is minted with \`${field}: ${word}\`, which \`trace.ts\` publishes no word for`);
          }
          if (table.sentence(word) === undefined) {
            unknown.push(`${file}: ${c.id} is minted with \`${field}: ${word}\`, which \`model/refusals.ts\` has no sentence for`);
          }
        }
      }
    }
    expect(unknown).toEqual([]);
    for (const [field, table] of Object.entries(tables)) {
      const carried = [...minted[field as keyof typeof minted]].sort();
      expect(
        carried,
        `the \`${field}\` words this app has sentences for and the words the vectors mint have ` +
          'moved apart',
      ).toEqual([...table.published].sort());
    }
  });

  it('has a sentence for every word a found transcript is refused with, and no sentence no exemplar mints', () => {
    // The found conversation screen draws a refusal from `FOUND_REFUSAL`, and a
    // word missing there would be a blank line where the reason should be.
    // Both directions, as for the refusal words above: a word the vectors
    // carry and the table lacks is a server ahead of the app, and a sentence
    // no exemplar mints is a table ahead of the protocol. Measured: the set of
    // `refused` words on `found_transcript` exemplars against the table's keys.
    const minted = new Set<string>();
    const unknown: string[] = [];
    for (const { file, suite } of mine) {
      const shapes = Object.entries(suite.shapes)
        .filter(([, info]) => info.kinds.includes('found_transcript'))
        .map(([shape]) => shape);
      for (const c of suite.cases.filter((x) => !x.mutation && shapes.includes(x.shape))) {
        const rec = c.input.json as Record<string, unknown>;
        if (typeof rec.refused !== 'string') continue;
        minted.add(rec.refused);
        if (!Object.prototype.hasOwnProperty.call(FOUND_REFUSAL, rec.refused)) {
          unknown.push(`${file}: ${c.id} is refused \`${rec.refused}\`, which \`model/found-words.ts\` has no sentence for`);
        }
      }
    }
    expect(unknown).toEqual([]);
    expect(minted.size, 'no found_transcript exemplar carried a refusal, so this checked nothing')
      .toBeGreaterThan(0);
    expect([...minted].sort(), 'the found refusal sentences and the minted words have moved apart')
      .toEqual(Object.keys(FOUND_REFUSAL).sort());
    expect([...FOUND_TRANSCRIPT_REFUSALS].sort()).toEqual([...minted].sort());
  });

  it('has a sentence for every word an app is refused with except the one never drawn, and no sentence no exemplar mints', () => {
    // `app_refused` exemplars mint one `reason` per `AppRefusal` word. The app
    // screen draws a refusal from `APP_REFUSAL_SENTENCE`; `superseded` has none
    // because the phone has already moved on to a newer open.
    const minted = new Set<string>();
    const unknown: string[] = [];
    for (const { file, suite } of mine) {
      const shapes = Object.entries(suite.shapes)
        .filter(([, info]) => info.kinds.includes('app_refused'))
        .map(([shape]) => shape);
      for (const c of suite.cases.filter((x) => !x.mutation && shapes.includes(x.shape))) {
        const rec = c.input.json as Record<string, unknown>;
        if (typeof rec.reason !== 'string') continue;
        minted.add(rec.reason);
        if (rec.reason !== 'superseded' && !Object.prototype.hasOwnProperty.call(APP_REFUSAL_SENTENCE, rec.reason)) {
          unknown.push(`${file}: ${c.id} is refused \`${rec.reason}\`, which \`model/refusals.ts\` has no sentence for`);
        }
      }
    }
    expect(unknown).toEqual([]);
    expect(minted.size, 'no app_refused exemplar carried a reason, so this checked nothing')
      .toBeGreaterThan(0);
    expect([...minted].filter((w) => w !== 'superseded').sort(), 'the app refusal sentences and the minted words have moved apart')
      .toEqual(Object.keys(APP_REFUSAL_SENTENCE).sort());
    expect(minted.has('superseded'), 'the word with no sentence must still be minted').toBe(true);
    expect(minted.has('resource-safety-unavailable')).toBe(true);
    expect(minted.has('disk-emergency')).toBe(true);
    expect(minted.has('disk-safety-unavailable')).toBe(true);
  });

  it('has a sentence for every closed word a launch is refused with, and no sentence no exemplar mints', () => {
    // `launch_ack` exemplars named `refused_<word>` mint one `reason` per
    // `LaunchRefusal` word (`crates/proto/src/payload.rs`). Every other
    // refusal reason on a launch is a sentence the server wrote, so only these
    // are walked. Both directions, as for the refusal words above.
    const minted = new Set<string>();
    const unknown: string[] = [];
    for (const { file, suite } of mine) {
      const shapes = Object.entries(suite.shapes)
        .filter(([, info]) => info.kinds.includes('launch_ack'))
        .map(([shape]) => shape);
      for (const c of suite.cases.filter((x) => !x.mutation && shapes.includes(x.shape))) {
        const named = /\.refused_(.+)$/.exec(c.id);
        if (named === null) continue;
        const rec = c.input.json as Record<string, unknown>;
        expect(rec.reason, `${file}: ${c.id} is named for a word it does not carry`).toBe(named[1]);
        const word = String(rec.reason);
        minted.add(word);
        if (!Object.prototype.hasOwnProperty.call(LAUNCH_REFUSAL_SENTENCE, word)) {
          unknown.push(`${file}: ${c.id} is refused \`${word}\`, which \`model/launch-outcome.ts\` has no sentence for`);
        }
      }
    }
    expect(unknown).toEqual([]);
    expect(minted.size, 'no launch_ack exemplar carried a closed refusal word, so this checked nothing')
      .toBeGreaterThan(0);
    expect([...minted].sort(), 'the launch refusal sentences and the minted words have moved apart')
      .toEqual(Object.keys(LAUNCH_REFUSAL_SENTENCE).sort());
  });

  it('skips a suite that does not declare this side, rather than asserting a vacuous pass', () => {
    // The envelope and the signed actions are Rust-only: this app casts frames
    // it reads and is the *writer* of a signed payload, not a reader of one.
    // Asserting a side that can only ever accept proves nothing, and this
    // codebase has paid for tests like that.
    for (const { file, suite } of legible) {
      if (suite.sides.includes(SIDE)) continue;
      expect(
        suite.cases.every((c) => c.verdict[SIDE] === undefined),
        `${file} withholds the \`${SIDE}\` side and yet carries ${SIDE} verdicts`,
      ).toBe(true);
    }
  });
});

for (const { file, suite } of mine) {
  describe(`conformance vectors — ${suite.suite} (${file})`, () => {
    if (suite.suite === 'tunel-cp.lifecycle-state-word') {
      it('covers known lifecycle words in both directions and accepts future words', () => {
        const known: Record<'independent' | 'native', readonly string[]> = {
          independent: KNOWN_INDEPENDENT_STATES,
          native: KNOWN_NATIVE_STATES,
        };
        const minted = { independent: new Set<string>(), native: new Set<string>() };
        const future = new Set<string>();
        for (const c of suite.cases.filter((item) => !item.mutation)) {
          const value = c.input.json as { execution_kind: 'independent' | 'native'; state: string };
          expect(measure(suite, c)).toBe('accept');
          if (value.state === 'future-state') {
            expect(isKnownLifecycleWord(value.execution_kind, value.state)).toBe(false);
            future.add(value.execution_kind);
          } else {
            expect(isKnownLifecycleWord(value.execution_kind, value.state)).toBe(true);
            minted[value.execution_kind].add(value.state);
          }
        }
        for (const kind of ['independent', 'native'] as const) {
          expect([...minted[kind]].sort()).toEqual([...known[kind]].sort());
          expect(future.has(kind)).toBe(true);
        }
      });
    }
    if (suite.suite === 'proto.server-payload') {
      it('projects the native activity row in the Rust vector and hides the obsolete spawn bit', () => {
        const activity = suite.cases.find((c) => c.id === 'activity.map');
        expect(activity, 'server-payload vectors include the activity map').toBeDefined();
        const parsed = parseActivity(activity!.input.json);
        expect(parsed.ok).toBe(true);
        if (!parsed.ok) return;
        const row = parsed.value.models.find((model) => model.id === 'native-0123456789abcdef');
        expect(row).toMatchObject({
          execution_kind: 'native', execution_scope: 'remote', native_state: 'running',
          native_generation: 4, workspace_id: 'workspace-a1b2', parent_id: 'tunel-a1b2',
          capabilities: { coordinator: false },
          native_capabilities: { direct_input: true, cooperative_cancel: false, file_root: false },
        });
        expect(row && 'can_spawn' in row).toBe(false);
        expect(row?.capabilities && 'can_spawn' in row.capabilities).toBe(false);
      });
    }

    if (suite.suite === 'proto.server-payload') {
      it('reads a found row as found, with no task label', () => {
        // A found row is told apart by `origin` alone; `native_task_label`
        // admits only `[a-z0-9_-]` and so cannot carry the row's label.
        const activity = suite.cases.find((c) => c.id === 'activity.found');
        expect(activity, 'server-payload vectors include a found row').toBeDefined();
        const parsed = parseActivity(activity!.input.json);
        expect(parsed.ok).toBe(true);
        if (!parsed.ok) return;
        const [row] = parsed.value.models;
        expect(row).toMatchObject({
          id: 'found/tunel-a1b2/4242-987654', origin: 'found', execution_kind: 'native',
          parent_id: 'tunel-a1b2', native_state: 'running',
        });
        expect(row && 'native_task_label' in row).toBe(false);
      });
    }

    it('has a validator for every shape it declares', () => {
      // Rule 1, and the reason the gate is worth having: a shape Rust adds is
      // a failure here until this app has a reader for it.
      const shapes = Object.keys(suite.shapes).sort();
      expect(shapes.length, `${file} declares no shapes`).toBeGreaterThan(0);
      for (const shape of shapes) expect(() => validatorFor(suite, shape)).not.toThrow();
    });

    it("agrees with this app's validators, case by case", () => {
      const disagreements: string[] = [];
      const outcomes = new Set<Outcome>();
      let measured = 0;
      for (const c of suite.cases) {
        const want = c.verdict[SIDE];
        if (!want) {
          disagreements.push(`${c.id}: no \`${SIDE}\` verdict in a suite that declares ${SIDE}`);
          continue;
        }
        if (want.outcome !== 'accept' && want.outcome !== 'reject') {
          disagreements.push(`${c.id}: \`${want.outcome}\` is not an outcome`);
          continue;
        }
        const got = measure(suite, c);
        measured += 1;
        outcomes.add(got);
        if (got !== want.outcome) {
          disagreements.push(
            `${c.id}: the file says ${SIDE} ${want.outcome}, this app's validator says ${got} ` +
              `— ${JSON.stringify(artefact(suite, c))}`,
          );
        }
      }
      expect(disagreements).toEqual([]);
      expect(measured, `${file} measured nothing`).toBe(suite.cases.length);
      // A validator stuck on one answer agrees with every case of one kind and
      // would look like a pass if the suite only ever asked for that kind.
      expect([...outcomes].sort(), `${file} never exercises both outcomes`).toEqual([
        'accept',
        'reject',
      ]);
    });

    it('exhibits every asymmetry it declares, measured rather than believed', () => {
      // Both directions, not only the one this side accepts. An entry saying
      // this app *refuses* what the other side reads is exactly as much of a
      // claim about this language, and a stale one of those would sit in the
      // file excusing a divergence that no longer happens.
      for (const a of suite.asymmetries) {
        const ours = a.accepted_by.includes(SIDE)
          ? 'accept'
          : a.rejected_by.includes(SIDE)
            ? 'reject'
            : undefined;
        if (ours === undefined) continue;
        const matching = suite.cases.filter((c) => exhibits(a, c));
        expect(
          matching.length,
          `${a.shape} at ${a.path} is declared rejected by ${a.rejected_by.join(', ')} and ` +
            `accepted by ${a.accepted_by.join(', ')}, and no case shows it — a stale declaration`,
        ).toBeGreaterThan(0);
        for (const c of matching) {
          expect(
            measure(suite, c),
            `${c.id}: the asymmetry says this app ${ours}s this (${a.why}), and it does not`,
          ).toBe(ours);
        }
      }
      // Every disagreement is declared. The parity check above already fails
      // on a validator that drifts, but this is what keeps the *reasons* in
      // the file honest: an undeclared divergence has nobody's argument
      // attached to it.
      const undeclared = suite.cases
        .filter((c) => {
          const ours = c.verdict[SIDE]?.outcome;
          return Object.entries(c.verdict).some(
            ([side, v]) => side !== SIDE && v && ours && v.outcome !== ours,
          );
        })
        .filter((c) => !suite.asymmetries.some((a) => exhibits(a, c)))
        .map((c) => c.id);
      expect(undeclared, `${file}: sides disagree where nothing says why`).toEqual([]);
    });
  });
}
