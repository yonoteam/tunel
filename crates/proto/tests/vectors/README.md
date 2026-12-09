# Conformance vectors — the format

Rust is the source of truth for this protocol. A Rust test **generates** the
files under this directory from the types and checks them in; the TypeScript
suite runs its own hand-written validators over the same files; a gate fails on
drift. That is how two hand-written parsers in two languages are held to one
protocol without `crates/proto` gaining a dependency — which is the constraint
the whole design exists to satisfy.

This file is the contract. More than one generator writes here and more than
one reader reads here, so read it before adding either.

## Where the files are, and who owns what

```
crates/proto/tests/vectors/
  README.md                     this file
  proto/                        written by crates/proto/tests/vectors.rs
  proto-update/                 written by crates/proto/tests/update_vectors.rs
  tunel-cp/                     written by crates/tunel-cp/tests/vectors.rs
```

**One subdirectory per generator, named after the crate that writes it.** A
second generator in the same crate adds a suffix (`proto-update`), and each
generator names its directory in its own `OWNED_DIR` constant. A
generator in another crate reaches this directory from its own manifest —
`Path::new(env!("CARGO_MANIFEST_DIR")).join("../proto/tests/vectors/<crate>")` —
rather than starting a second location. Everything on the wire is one protocol
and a reader that has to look in two places will eventually look in one.

A generator owns its directory completely:
it writes every `*.json` in it and fails if it finds one it did not write, which
is what catches a suite that was renamed or dropped and left a stale file behind
— a stale file is read by the other language exactly as if it were current.
No vector data is shared between generators: no index, no manifest, no
ordering. Generators may share derivation code (`proto::testing::vectors`) but
never data. A new generator adds a directory and a line to the listing above,
and changes nothing else here.

A reader finds its work by globbing `crates/proto/tests/vectors/*/*.json`. It
must not hardcode the list.

Regenerate with the owning generator's own command, printed in the failure
message:

```
TUNEL_UPDATE_VECTORS=1 cargo test -p proto --test vectors           # proto/
TUNEL_UPDATE_VECTORS=1 cargo test -p proto --test update_vectors    # proto-update/
TUNEL_UPDATE_VECTORS=1 cargo test -p tunel-cp --test vectors        # tunel-cp/
```

Then read the diff. A change to it is a change to the protocol, and the point of
checking these in is that the diff is what review sees.

## A suite file

```jsonc
{
  "format": "tunel-vectors/1",
  "suite": "proto.server-payload",
  "generator": "crates/proto/tests/vectors.rs",
  "surface": "the bodies the server sends a device, read above rejoin",
  "subject": "json",                 // or "text"
  "signed": false,
  "unknown_fields": "tolerated",     // or "rejected"
  "sides": ["rust", "ts"],
  "asymmetries": [ … ],
  "shapes": { "<shape>": { "kinds": ["…"], "note": "…" } },
  "cases": [ … ]
}
```

- **`subject`** says what a parser is handed. `json` — `input.json` is the
  artefact, and a reader may re-serialize it. `text` — `input.text` is the
  artefact **verbatim**, and a reader must not put a re-serialized value in its
  place. The signed actions are `text` because a signature covers a string, and
  because a key written twice survives in bytes and not in a value.
- **`unknown_fields`** is the strictness table, stated per surface rather than
  once for the protocol. Signed payloads are `rejected` — a field the signer
  wrote and the server ignored changes the meaning of what was signed. The
  envelope and every read path are `tolerated`, because leniency is what allows
  an additive change without a version bump, and a version bump is a phone that
  shows nothing until the operator force-closes it.
- **`shapes`** maps a shape name to the frame kinds that carry it (empty where
  the shape is not a frame body). Three kinds can share one shape.

## A case

```jsonc
{
  "id": "chat_ack.delivered.retype.delivered",
  "shape": "chat_ack",
  "from": "chat_ack.delivered",                        // absent on an exemplar
  "mutation": { "op": "retype", "path": "/delivered" },// absent on an exemplar
  "note": "…",                                         // exemplars only
  "input": { "json": { … } },                          // or { "text": "…" }
  "verdict": {
    "rust": { "outcome": "reject", "fault": "malformed" },
    "ts":   { "outcome": "accept" }
  }
}
```

- **`id`** is `<shape>.<exemplar>[.<op>.<path>]`, with the JSON pointer's
  slashes written as dots. Stable, so a case can be named in a review.
- **`outcome`** is `accept` or `reject` and is the whole assertion: hand the
  artefact to that side's parser for `shape` and require that outcome.
- **`fault`** is optional and is the refusing side's **own** closed vocabulary
  (`missing_field`, `wrong_type`, `unknown_field`, `unknown_action`, `malformed`
  for a signed action, since those words travel into the operator's trace;
  `malformed`, `empty`, `invalid`, `piece`, `wrong_kind`, `no_body` for a
  server body).
  It is measured, never asserted. A side with no such vocabulary omits it, and a
  reader that does not have the concept ignores it.

### Mutation ops

| `op` | what it does | `path` |
| --- | --- | --- |
| `remove` | deletes the member | pointer to it |
| `retype` | replaces it with the canonical wrong type for its JSON type — string→`7`, number→`"7"`, boolean→`"false"`, array→`"not-a-list"`, object→`"not-an-object"`, null→`7` | pointer to it |
| `null` | replaces it with `null`; not emitted where it already is | pointer to it |
| `empty` | replaces a non-empty string with `""` | pointer to it |
| `unknown_field` | adds `a_field_from_a_later_server` to an object | pointer to the **object** (`""` for the top) |
| `structural` | a fault that is about no field; `what` names it | absent |

`retype`, `null` and `empty` are the three shapes of "present and wrong", and
`remove` is "absent" — kept apart because they are different faults and a reader
that reported them identically would be one that had defaulted the field and
then noticed the default.

## The part that is easy to get wrong

**A must-reject exemplar belongs to a side.** Writer and reader are not equally
strict here, deliberately: `Heartbeat.t` is required by the Rust type and the
client's `parseHeartbeat` **cannot fail at all**, because what proves the kill
switch is still there is that the frame arrived and not what it said — a reader
that refused a beat would take the "kill switch may be down" warning down with
it and nothing would go red. `chat_ack.delivered` is the same shape: strict in
Rust, unread by the client's `parseAck`.

So `verdict` is per side and the sides are allowed to disagree. A format with
one shared reject list per shape would force somebody to weaken one side to make
the gate pass, which is the opposite of the point. Every disagreement is
declared in the suite's `asymmetries`, with the reason:

```jsonc
{ "shape": "heartbeat", "path": "*", "rejected_by": ["rust"],
  "accepted_by": ["ts"], "why": "…" }
```

**`sides` lists only the languages that have a reader for the surface.** The
envelope and the signed actions are `["rust"]` today: the client casts what it
parses and validates per body instead, and it is the *writer* of a signed
payload rather than a reader of one. Asserting a side that can only ever accept
is a vacuous pass, and this codebase has paid for those. Growing a real
validator on the other side is a table entry in the generator plus a
regeneration — not an edit to a file.

## What a reader must do

1. **Fail on a shape it has no validator for**, in a suite that declares its
   side. That is the mechanism by which a new type in Rust becomes visible in
   TypeScript; a reader that skipped the unknown shape would make the whole set
   silently incomplete.
2. **Skip a suite that does not declare its side.** Not fail — there is nothing
   to say about it.
3. **Fail on an unknown `format`.** The version is there so a reader breaks
   loudly rather than misreading.
4. Feed `input.text` verbatim where the subject is `text`.

## What these vectors do not reach, measured rather than assumed

- **Number domains.** `retype` swaps a JSON type, so a negative in a `u64` or a
  fraction in an integer is not generated. Rust refuses both and JavaScript has
  one number type; that difference is real and uncovered.
- **Round-tripping.** An exemplar is the bytes its type serializes to, so the
  writer's output is pinned by construction, but nothing here asserts that a
  parsed value re-emits the same bytes. `crates/proto/tests/payload.rs` does.
- **Ordering and duplicate keys**, except where the subject is `text`. A JSON
  value cannot express either.
- **What a parser keeps, beyond its verdict, on the Rust side.** The
  TypeScript reader adds two field-level checks over every exemplar it
  accepts (`pwa/test/vectors.test.ts`, *field by field*): every value sent
  must be in the parsed result under the same member name (or its camelCase
  spelling), and every member the validator reads must be set by at least one
  exemplar, since a field no exemplar sets gets no generated mutation. Each
  exception is declared with its reason, and a declaration that stops applying
  fails. A value the app moves to another name, or turns into a sentence, is
  one of those declarations; two members with the same name and value can
  still mask each other. Nothing compares Rust's retained fields: Rust's
  reader is the type, and its exemplar is the type serialized.
- **The kind an envelope declares.** The suites are separate: a server body is
  checked as a body, and which frame kinds may carry it is `shapes[…].kinds`,
  not an assertion.

Equivalence between the two languages holds where the vectors reach and no
further. The per-field rule is what bounds it, and the walkthrough and the
device stories are what cover the rest.
