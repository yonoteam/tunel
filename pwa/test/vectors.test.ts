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
} from '../src/model/trace-rows.js';
import { rootInnerString, ROOT_INNER_ACTION } from '../src/deploy-identity.js';
import { APP_REFUSAL_SENTENCE, commandWord, refusalSentence, REFUSAL_SENTENCE } from '../src/model/refusals.js';
import { FOUND_REFUSAL } from '../src/model/found-words.js';
import { FOUND_TRANSCRIPT_REFUSALS } from '../src/model/types.js';
import { LAUNCH_REFUSAL_SENTENCE } from '../src/model/launch-outcome.js';
import { DEPLOY_REFUSED_SENTENCE, DEPLOY_ROLLBACK_CAUSE } from '../src/views/deploy.js';
import { KNOWN_INDEPENDENT_STATES, KNOWN_NATIVE_STATES, isKnownLifecycleWord } from '../src/model/lifecycle-facts.js';

/** Rust generates protocol vectors under `crates/proto/tests/vectors/` and
 * tests its own verdicts. This suite runs the app validators against each
 * declared `ts` verdict. The format contract is
 * `crates/proto/tests/vectors/README.md`:
 *
 * 1. Fail if a suite declares this side but a shape has no validator.
 * 2. Skip suites that do not declare this side.
 * 3. Reject unknown formats before inspecting their contents.
 * 4. Pass text subjects verbatim.
 *
 * Deliberate parser differences must remain measurable. For example, the app
 * accepts any heartbeat because arrival establishes kill-switch reachability.
 * The connection uses arrival to clear the "kill switch may be down" warning
 * and restart its deadline, independently of body validity. The validator
 * must not classify a reachable kill switch as lost because of body fields.
 * Rust still requires `Heartbeat.t` so malformed writers fail validation.
 * Require each declared asymmetry to occur and each observed disagreement
 * to have a declaration, preventing stale or unexplained exceptions.
 *
 * This measures agreement, not authority enforcement. The security boundary
 * is `crates/tunneld/src/session.rs`, not the app's `frame-body.ts` validators. */

/** Change the generator format when readers must change. Reject other
 *  versions rather than interpret them using this contract. */
const FORMAT = 'tunel-vectors/1';

/** The TypeScript verdict side. The reader skips suites that do not declare it. */
const SIDE = 'ts';

/** Rust owns generated vectors. Discover one JSON level per generator
 *  directory so new generators require no separate reader file list. */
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
  /** TypeScript parsers return sentences rather than a closed fault vocabulary.
   *  Ignore this field as the format permits for sides without that concept. */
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
  /** The path matches an exact JSON pointer, descendants under a pointer ending `/*`,
   *  or the entire shape with `*`. See `pathCovers`. */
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
  /** The filename used in failure reports: `<generator dir>/<file>`. */
  file: string;
  suite: Suite;
}

/** Discover suites without an index so a new generator directory cannot
 *  remain untested while all listed suites pass. */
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
/** Check format before filtering sides: interpreting sides in an unknown
 *  format could incorrectly skip a suite this reader cannot parse. */
const legible = all.filter((f) => f.suite.format === FORMAT);
const mine = legible.filter((f) => f.suite.sides.includes(SIDE));

/** Transcribe the `PARSERS` vocabulary independently. Require vectors for
 *  every validator and a validator for every vector kind so omissions on
 *  either side fail coverage. */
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
  'file_write',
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
  'preview_refused',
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

/** Trace body shapes share the `trace` frame kind and differ by internal
 *  `type`/`subtype`, so frame-kind dispatch cannot distinguish them. Register
 *  shape readers that call the real app dispatch instead of duplicating its
 *  validation.
 *
 *  For these shapes, rejection means the app renders raw data rather than
 *  the claimed typed item. The record remains visible: `toTraceItems` must
 *  not discard an unknown record from a newer harness. */
type ShapeReader = (body: unknown) => Parsed<unknown>;

/** Imported items can wrap a raw item. Checking only the outer kind would
 *  misclassify that fallback as successful typed parsing. */
const fellToRaw = (item: TraceItem): boolean =>
  item.kind === 'raw' || (item.kind === 'imported' && item.item.kind === 'raw');

/** Place nested shapes in their real record envelopes. For example, validate
 *  cards inside approval requests instead of exporting and testing a card
 *  validator outside its production call path. */
function readsAs(kind: TraceItem['kind'], place: (body: unknown) => unknown = (b) => b): ShapeReader {
  return (body) => {
    const items = toTraceItems(place(body));
    // No rows is a visibility failure, not ordinary rejection to raw data.
    // Throw so an unknown record silently disappearing cannot count as a
    // successful rejection verdict.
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

/** Vary only the card within the envelope written by `request_record` in
 *  `daemon/approvals.rs`. An incorrect fixed envelope would make even valid
 *  card exemplars fail, exposing the fixture mismatch. */
const REQUEST_AROUND_A_CARD = {
  type: 'tunel',
  subtype: 'approval_request',
  request_id: 'req-1',
  tool_name: 'Bash',
  display_name: 'Bash',
  suggestions: [],
};

/** Mirror `proto::update::DEPLOY_INNER_ACTION` independently so vectors can
 *  detect different signature bytes on the two sides. */
const DEPLOY_INNER_ACTION = 'tunel.deploy.inner/1';

/** Independently reconstruct `proto::update::deploy_inner_string` for this
 *  conformance test. Object insertion order gives alphabetical string keys
 *  (`action`, `bundle_sha256`, `request_id`, `serial`), matching the Rust
 *  `serde_json::Map` backed by `BTreeMap` in this workspace. Different field
 *  order would produce a signature the updater cannot verify.
 *
 *  Product signing uses `deployInnerString` in `deploy-identity.ts`. This
 *  helper is only the vector reader's reconstruction. */
function deployInnerString(requestId: string, bundleSha256: string, serial: number): string {
  return JSON.stringify({
    action: DEPLOY_INNER_ACTION,
    bundle_sha256: bundleSha256,
    request_id: requestId,
    serial,
  });
}

/** Reconstruct canonical bytes from the text's embedded values and compare
 *  to the original string, as `deploy_inner_reconstructs` does in Rust. A
 *  parsed-and-reserialized value cannot establish signature-byte equality. */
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
  // The suite rejects unknown fields because neither signed-byte builder
  // emits them. They cannot be ignored when verifying reconstruction.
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

/** Compare text verbatim to the product `rootInnerString` builder using
 *  its embedded values, matching Rust's `root_inner_reconstructs`. The
 *  `awkward_characters` cases check JSON.stringify/serde_json agreement for
 *  quotes, backslashes, controls, bidi, zero-width and empty arguments. */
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
  imported_item: readsAs('imported'),
  imported_boundary: readsAs('importedBoundary'),
  approval_card: readsAs('approval', (card) => ({ ...REQUEST_AROUND_A_CARD, card })),
  deploy_inner: deployInnerReader,
  root_inner: rootInnerReader,
};

/** A shape named `toString` must have no reader, rather than select an
 *  inherited function. */
function readerFor(shape: string): ShapeReader | undefined {
  return Object.prototype.hasOwnProperty.call(SHAPE_READERS, shape)
    ? SHAPE_READERS[shape]
    : undefined;
}

/** Resolve real app validators from the suite's frame kinds, or a registered
 *  reader for shapes without distinct frame kinds. Missing validators must
 *  throw: skipping would conceal incomplete conformance coverage. */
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

/** Pass JSON subjects as values and text subjects as original strings.
 *  Signatures cover bytes. Parsing can discard duplicate keys. */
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

/** The helper returns a mutation's pointer, or `*` for exemplars and faults without a field. */
function pathOf(c: Case): string {
  return c.mutation?.path ?? '*';
}

/** The helper matches `*` for a whole shape, an exact pointer, or descendants under a
 *  pointer ending `/*`. A descendant prefix avoids repeating an asymmetry
 *  per field in every generated array element. It must retain the slash:
 *  `/devices/*` covers `/devices/0` and `/devices/0/name`, not `/devices`.
 *  Both the Rust and TypeScript validators reject a body with no `devices`
 *  array. Allowing `/devices` to match would extend the member-only parsing
 *  exception to whole-array validation. JSON pointer tokens escape `/` as
 *  `~1`, so terminal `/*` is unambiguous as descendant syntax. */
function pathCovers(declared: string, path: string): boolean {
  if (declared === '*') return true;
  if (declared.endsWith('/*')) {
    // Retain the slash so the parent pointer itself is excluded.
    const below = declared.slice(0, -1);
    return path.startsWith(below);
  }
  return declared === path;
}

/** The helper matches shape, path and disagreement direction. A whole-shape `*` without
 *  direction would also excuse reversed disagreements, such as TypeScript
 *  accepting a shape Rust rejects when only the reverse was declared. */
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
    // Require suites and TypeScript coverage so empty discovery or removing
    // every `ts` declaration cannot make all subsequent loops pass vacuously.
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
    // A reader left registered after a shape rename can appear covered while
    // no suite exercises it. Require coverage in this direction as well.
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
    // Report missing words directly, in addition to parser-verdict failures.
    // Dispatch-derived `RECORD_TYPES` and `TUNEL_SUBTYPES` cannot pass from a
    // separate manual list that repeats the same omission.
    const unknown: string[] = [];
    let walked = 0;
    for (const { file, suite } of mine) {
      // Mutations deliberately introduce wrong-namespace words. Check emitted
      // vocabulary only through unmutated exemplars.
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
    // Refusal command/reason vocabularies from `crates/proto/src/link.rs` are
    // neither record types nor subtypes. Refused frames also lack `type`, so
    // the record-vocabulary test misses them. Four app tables read these words.
    // Display fallbacks conceal missing sentences unless checked explicitly.
    //
    // Compare both directions: every emitted word needs a sentence, and every
    // table entry needs an exemplar so app and protocol additions cannot diverge.
    const unknown: string[] = [];
    const minted = { command: new Set<string>(), because: new Set<string>() };
    const tables = {
      command: { published: REFUSED_COMMANDS as readonly string[], sentence: commandWord },
      because: { published: REFUSAL_REASONS as readonly string[], sentence: refusalSentence },
    };
    expect(Object.keys(REFUSAL_SENTENCE).sort()).toEqual([...REFUSAL_REASONS].sort());
    for (const { file, suite } of mine) {
      // Mutations can contain wrong-namespace or empty words. Check only emitted
      // exemplar vocabulary.
      for (const c of suite.cases.filter((x) => !x.mutation)) {
        const body = c.input.json;
        if (body === null || typeof body !== 'object') continue;
        const rec = body as Record<string, unknown>;
        for (const [field, table] of Object.entries(tables)) {
          const word = rec[field];
          if (typeof word !== 'string') continue;
          minted[field as keyof typeof minted].add(word);
          if (!table.published.includes(word)) {
            unknown.push(`${file}: ${c.id} is minted with \`${field}: ${word}\`, which \`trace-rows.ts\` publishes no word for`);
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
    // Missing `FOUND_REFUSAL` entries would leave a blank reason on the found
    // screen. Require equality between exemplar refusal words and table keys to
    // catch additions or removals on either side.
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
    // App refusals need display sentences except `superseded`: that result
    // belongs to an open request already replaced by a newer one.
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
    // Only `refused_<word>` launch exemplars use the closed `LaunchRefusal`
    // vocabulary (`crates/proto/src/payload.rs`). Other launch refusal reasons
    // are server-written sentences. Compare closed words in both directions.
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

  it('has a sentence for every update reason word the exemplars carry, and no sentence no exemplar mints', () => {
    // A `refused` result names its cause in a word of
    // `proto::update::deploy_reason::REFUSED`, a rollback in a word of
    // `ROLLBACK`. Compare each table with the words minted, both ways.
    const refused = new Set<string>();
    const rollback = new Set<string>();
    const unknown: string[] = [];
    for (const { file, suite } of mine) {
      const shapes = Object.entries(suite.shapes)
        .filter(([, info]) => info.kinds.includes('deploy_result'))
        .map(([shape]) => shape);
      for (const c of suite.cases.filter((x) => !x.mutation && shapes.includes(x.shape))) {
        const rec = c.input.json as Record<string, unknown>;
        if (typeof rec.reason !== 'string') continue;
        const isRefusal = rec.outcome === 'refused';
        const table = isRefusal ? DEPLOY_REFUSED_SENTENCE : DEPLOY_ROLLBACK_CAUSE;
        (isRefusal ? refused : rollback).add(rec.reason);
        if (!Object.prototype.hasOwnProperty.call(table, rec.reason)) {
          unknown.push(`${file}: ${c.id} carries \`${rec.reason}\`, which \`views/deploy.ts\` has no sentence for`);
        }
      }
    }
    expect(unknown).toEqual([]);
    expect(refused.size, 'no refused deploy_result exemplar carried a reason, so this checked nothing').toBeGreaterThan(0);
    expect(rollback.size, 'no rollback deploy_result exemplar carried a reason, so this checked nothing').toBeGreaterThan(0);
    expect([...refused].sort(), 'the refusal sentences and the minted words have moved apart')
      .toEqual(Object.keys(DEPLOY_REFUSED_SENTENCE).sort());
    expect([...rollback].sort(), 'the rollback causes and the minted words have moved apart')
      .toEqual(Object.keys(DEPLOY_ROLLBACK_CAUSE).sort());
  });

  it('skips a suite that does not declare this side, rather than asserting a vacuous pass', () => {
    // Envelope and signed-action suites declare only Rust. The app casts
    // envelopes and writes signed payloads. Pretending it validates them would
    // produce accept-only tests that establish no parser behaviour.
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
        // Found identity comes from `origin`. Its display label cannot use
        // `native_task_label`, which permits only `[a-z0-9_-]`.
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
      // Adding a Rust shape must fail until the app registers its validator.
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
      // Require both outcomes so an always-accept or always-reject validator
      // cannot pass against cases exercising only its constant answer.
      expect([...outcomes].sort(), `${file} never exercises both outcomes`).toEqual([
        'accept',
        'reject',
      ]);
    });

    it('exhibits every asymmetry it declares, measured rather than believed', () => {
      // Check asymmetries in either direction. A stale declaration could excuse
      // a disagreement that the validators no longer exhibit.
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
      // Require reasons for all declared cross-language differences, in addition
      // to measuring each side's verdict against its current validator.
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


/** Field-level agreement, beyond accept and reject. Two parsers can both
 *  accept a body while one silently drops a field the other uses, and the
 *  verdicts above cannot see that. These two checks bound it from this side.
 *
 *  Each key is `<suite> <shape>`, each path a JSON pointer with array
 *  indexes written `*`. Both checks fail on an entry that no longer
 *  applies, so a stale reason cannot outlive the code it describes. */
type FieldReasons = Record<string, Record<string, string>>;

/** Trace bodies pass through `toTraceItems`, which probes every record for
 *  the store's envelope fields before dispatching on its type. They belong to
 *  that dispatch, not to the shape. */
const TRACE_ENVELOPE_PROBES = {
  '/raw': 'probed by `toTraceItems` for a native-history wrapper before dispatch',
  '/event_id': 'probed by `toTraceItems` for a native-history wrapper before dispatch',
  '/omitted_bytes': 'probed by `toTraceItems` for an over-size placeholder before dispatch',
};

/** Values an accepted exemplar sends that are not in the parsed result. */
const NOT_KEPT: FieldReasons = {
  'proto.server-payload activity': {
    '/models/*/capabilities/can_spawn': 'validated by `parseCapabilities` and left out of the projection, so it cannot authorize a control',
  },
  'proto.server-payload finished_children_answer': {
    '/rows/*/capabilities/can_spawn': 'validated by `parseCapabilities` and left out of the projection, so it cannot authorize a control',
    '/entries/*/row/capabilities/can_spawn': 'validated by `parseCapabilities` and left out of the projection, so it cannot authorize a control',
  },
  'proto.server-payload chat_ack': {
    '/delivered': 'read from the raw body by `ack` in `model/chat.ts`, after correlation',
    '/reason': 'read from the raw body by `ack` in `model/chat.ts`, for display only',
  },
  'proto.server-payload launch_ack': {
    '/reason': 'read from the raw body by `noteLaunchAck` in `conn-lifecycle.ts`, for display only',
  },
  'proto.server-payload listing': {
    '/nonce': 'correlated by `ConnFiles.noteListing` before parsing, so the parser does not return it',
  },
  'tunel-cp.imported imported_boundary': {
    '/subtype': 'kept as the item\'s `boundary`',
    '/type': 'the record type `toTraceItems` dispatches on',
    '/source': '`terminal` is its one value and nothing draws it',
    '/cause': 'translated into this app\'s own sentence through `UNREADABLE_CAUSE_LINE`',
    '/reason': 'the server\'s English; the line drawn is this app\'s own sentence for the cause',
    '/unreadable_lines': 'drawn as a count inside the boundary\'s sentence',
  },
  'tunel-cp.imported imported_record': {
    '/type': 'the record type `toTraceItems` dispatches on',
    '/message/content/*/type': 'selects how a content block is drawn, then dropped',
    '/source': '`terminal` is its one value and nothing draws it',
    '/tunel_origin': 'decides whether user text is drawn as the operator\'s words, then dropped',
  },
  'tunel-cp.imported imported_item': {
    '/type': 'the record type `toTraceItems` dispatches on',
    '/item/content/*/type': 'selects how a content block is drawn, then dropped',
    '/source': '`terminal` is its one value and nothing draws it',
    '/tunel_origin': 'decides whether user text is drawn as the operator\'s words, then dropped',
    '/item/id': 'the Codex item\'s own id; a text row carries no id',
    '/item/type': 'selects the Codex mapper branch, then dropped',
  },
  'tunel-cp.trace-marker marker': {
    '/subtype': 'kept as the item\'s `mark`',
    '/state_since': 'kept as the item\'s `at`',
    '/type': 'the record type `toTraceItems` dispatches on',
    '/because': 'translated through the refusal sentence tables (checked above, word by word)',
    '/command': 'translated through the refusal sentence tables (checked above, word by word)',
    '/reason': 'replaced by this app\'s own wording for the account of a stop',
  },
};

/** Fields this app's validator reads that no accepted exemplar sets. A field
 *  no exemplar sets gets no generated mutation, so neither side is checked
 *  on it; the fix is an exemplar in the generator, not an entry here. */
const NOT_SET: FieldReasons = {
  'proto.server-payload chat_ack': {
    '/result': 'the ack parser is shared with launch and resume acks; a chat ack carries no result',
  },
  'tunel-cp.imported imported_boundary': { ...TRACE_ENVELOPE_PROBES },
  'tunel-cp.imported imported_record': {
    ...TRACE_ENVELOPE_PROBES,
    '/subtype': 'probed to tell a boundary from a record; a record has none',
    '/item': 'probed to tell a Codex item from a transcript record; `imported_item` sets it',
  },
  'tunel-cp.imported imported_item': {
    ...TRACE_ENVELOPE_PROBES,
    '/subtype': 'probed to tell a boundary from an item; an item has none',
    '/item/author': 'the harness\'s own item content, opaque to the writer; Codex trace tests cover it',
    '/item/moderation': 'the harness\'s own item content, opaque to the writer; Codex trace tests cover it',
  },
  'tunel-cp.trace-marker marker': { ...TRACE_ENVELOPE_PROBES },
};

const pointerShape = (path: string): string => path.replace(/\/\d+(?=\/|$)/g, '/*');

function acceptedExemplars(): Array<{ suite: Suite; c: Case; key: string }> {
  return mine.filter((f) => f.suite.subject === 'json').flatMap(({ suite }) => suite.cases
    .filter((c) => !c.mutation && c.verdict[SIDE]?.outcome === 'accept')
    .map((c) => ({ suite, c, key: `${suite.suite} ${c.shape}` })));
}

function undeclaredAndStale(found: Map<string, Set<string>>, declared: FieldReasons): string[] {
  const out: string[] = [];
  for (const [key, paths] of found) {
    for (const path of paths) {
      if (declared[key]?.[path] === undefined) out.push(`${key} ${path}: not declared`);
    }
  }
  for (const [key, paths] of Object.entries(declared)) {
    for (const path of Object.keys(paths)) {
      if (!found.get(key)?.has(path)) out.push(`${key} ${path}: declared but no longer the case`);
    }
  }
  return out.sort();
}

describe('conformance vectors, field by field', () => {
  it('keeps every value an accepted exemplar sends, or says why not', () => {
    const leaves = (v: unknown, path: string, out: Array<[string, unknown]>): void => {
      if (v === null || v === undefined) return;
      if (Array.isArray(v)) { v.forEach((x, i) => leaves(x, `${path}/${i}`, out)); return; }
      if (typeof v === 'object') {
        for (const [k, x] of Object.entries(v as object)) leaves(x, `${path}/${k}`, out);
        return;
      }
      out.push([path, v]);
    };
    // A sent value counts as kept when the parsed result holds the same value
    // under the same member name, or its camelCase spelling. Matching by name
    // and value rather than by path keeps the check independent of how this
    // app nests its result, while two fields holding the same value no longer
    // mask each other. A value moved under another name must be declared.
    const camel = (k: string): string => k.replace(/_([a-z])/g, (_m, ch: string) => ch.toUpperCase());
    const kept = (v: unknown, name: string, out: Set<string>, seen = new Set<unknown>()): void => {
      if (v === null || v === undefined) return;
      if (typeof v !== 'object') { out.add(`${name}=${JSON.stringify(v)}`); return; }
      if (seen.has(v)) return;
      seen.add(v);
      if (v instanceof Map) { for (const [k, x] of v) kept(x, String(k), out, seen); return; }
      if (v instanceof Set) { for (const x of v) kept(x, name, out, seen); return; }
      for (const [k, x] of Object.entries(v as object)) kept(x, Array.isArray(v) ? name : k, out, seen);
    };
    const lastName = (path: string): string => {
      const parts = path.split('/').filter((p) => !/^\d+$/.test(p));
      return parts[parts.length - 1] ?? '';
    };
    const dropped = new Map<string, Set<string>>();
    const all = acceptedExemplars();
    expect(all.length, 'no accepted exemplar to compare').toBeGreaterThan(0);
    for (const { suite, c, key } of all) {
      const parsed = validatorFor(suite, c.shape)(artefact(suite, c));
      expect(parsed.ok, `${c.id} is declared accepted`).toBe(true);
      if (!parsed.ok) continue;
      const got = new Set<string>();
      kept(parsed.value, '', got);
      const sent: Array<[string, unknown]> = [];
      leaves(c.input.json, '', sent);
      for (const [path, value] of sent) {
        const name = lastName(path);
        const v = JSON.stringify(value);
        if (!got.has(`${name}=${v}`) && !got.has(`${camel(name)}=${v}`)) {
          let paths = dropped.get(key);
          if (!paths) dropped.set(key, (paths = new Set()));
          paths.add(pointerShape(path));
        }
      }
    }
    expect(undeclaredAndStale(dropped, NOT_KEPT)).toEqual([]);
  });

  it('reads no field that every exemplar leaves unset, or says why', () => {
    // Record each member the validator looks up, present or not, through a
    // proxy over the exemplar. Functions and array internals are not fields.
    const watch = (v: unknown, path: string, log: Set<string>): unknown => {
      if (v === null || typeof v !== 'object') return v;
      return new Proxy(v as object, {
        get(target, k, receiver) {
          const x = Reflect.get(target, k, receiver);
          if (typeof k !== 'string' || typeof x === 'function') return x;
          if (Array.isArray(target) && !/^\d+$/.test(k)) return x;
          log.add(pointerShape(`${path}/${k}`));
          return watch(x, `${path}/${k}`, log);
        },
      });
    };
    const present = (v: unknown, path: string, out: Set<string>): void => {
      if (v === null || typeof v !== 'object') return;
      for (const [k, x] of Object.entries(v as object)) {
        out.add(pointerShape(`${path}/${k}`));
        present(x, `${path}/${k}`, out);
      }
    };
    const read = new Map<string, Set<string>>();
    const set = new Map<string, Set<string>>();
    for (const { suite, c, key } of acceptedExemplars()) {
      if (!read.has(key)) { read.set(key, new Set()); set.set(key, new Set()); }
      validatorFor(suite, c.shape)(watch(c.input.json, '', read.get(key)!));
      present(c.input.json, '', set.get(key)!);
    }
    const unset = new Map<string, Set<string>>();
    for (const [key, paths] of read) {
      const never = [...paths].filter((p) => !set.get(key)!.has(p));
      if (never.length > 0) unset.set(key, new Set(never));
    }
    expect(undeclaredAndStale(unset, NOT_SET)).toEqual([]);
  });
});
