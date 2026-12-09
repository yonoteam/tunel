#!/usr/bin/env node
// The walkthrough's stand-in for `codex app-server`: newline-delimited JSON-RPC
// on stdio, speaking the server half of the protocol the installed
// `codex-cli 0.147.0` speaks. It is the Codex counterpart of
// `fake-harness.sh`, and it exists for the same reason — a story that asserts
// on what the phone shows is only worth having if the thing behind it behaves
// the way the real server does.
//
// Everything below that is marked "measured" was observed against the
// installed binary in a probe of 23 August 2026, or was
// measured while writing this file. Anything not marked that way is a shape
// taken from the binary's own generated TypeScript,
// which is evidence about types and not about
// behaviour. A fixture that is *more forgiving* than the real server lets a
// broken client ship green, so the awkward parts are reproduced deliberately:
//
//   - **The reply comes first, then unsolicited notifications.** Measured:
//     `initialize` is answered, and `configWarning` and
//     `remoteControl/status/changed` follow immediately, before anything asked
//     for them. `thread/start` is answered and *then* `thread/started` is
//     emitted. A client that reads the next line as its reply is wrong from
//     the first exchange onward, and this fixture makes that wrongness happen.
//   - **A malformed line draws no reply at all.** Measured. A client with no
//     deadline of its own parks forever, and nothing here will rescue it.
//   - **Notifications carry `emittedAtMs`** beside `method` and `params`.
//     Measured.
//   - **`expectedTurnId` is enforced on `turn/steer`.** It is a required field
//     on `TurnSteerParams`, whose own doc says the request fails when it does
//     not match the currently active turn. A fixture that accepted a steer
//     without it would let the steer path ship broken.
//   - **Ids are numbers here and strings are accepted.** `RequestId` is
//     `string | number` on this protocol, so a client that narrows to one
//     loses replies.
//
// ## Context usage and compaction
//
// `thread/tokenUsage/updated` is emitted once per operator turn, and its
// shape here is an **assumption**, not a measurement: the probe built to
// observe a real one hit 401s on every call
// (30 August 2026). What is
// written below is that probe's type dump
// (`ThreadTokenUsageUpdatedNotification` / `ThreadTokenUsage` /
// `TokenUsageBreakdown`), which is evidence about types and not behaviour.
// `total` keeps growing turn over turn and `last` does not, so a story can
// prove a client reads `last` and never `total` — which is the one property
// the design turns on. `FAKE_CODEX_NO_CONTEXT_WINDOW=1` reports a `null`
// `modelContextWindow`, exercising "reported without a window"; whether this
// harness ever does that for real is also unmeasured.
//
// `thread/compact/start` is accepted and run as a turn: `turn/started`, an
// `item/completed` whose item carries `"type":"contextCompaction"`, then
// `turn/completed`. That item type is the **one measured fact** in this
// section (30 August 2026) — the
// shim's own discriminator for "this turn is a compaction, not the
// operator's" — and everything else about the shape (the notification order,
// whether a real compaction ever fails) is assumed, not observed.
//
// ## On argv[0], and why this is not wrapped in a shell script
//
// `fake-harness.sh` re-execs itself under its own basename (`exec -a`) because
// the control plane's `session_in_use` scan asks whether any process's
// `argv[0]` file name matches the configured harness binary's *and* carries
// the session id as a complete argument. A `.mjs` script cannot do that: the
// kernel puts the interpreter in `argv[0]`, so this stands in the process
// table as `node`.
//
// That is left alone on purpose, and the reason is not "it was inconvenient".
// For a Codex resident the scan cannot match whatever `argv[0]` says, because
// the *other* half of its test can never be satisfied: `codex resume` reaches
// a thread through its picker or `--last` and never puts the thread id in
// argv. The control plane records that as a known weakening at the site
// (`daemon/mod.rs`), rather than as protection. So a wrapper here would buy
// nothing real — and would cost something: it would make this fixture able to
// look like a held Codex session in a way no actual Codex terminal ever does,
// which is a story asserting behaviour that cannot occur in production. One
// file, run directly, standing in the process table as honestly as it can.
//
// ## What a story can ask for
//
// Triggers are substrings of the operator's own text, the same shape
// `fake-harness.sh` uses. They are matched on a `turn/start` prompt and on a
// `turn/steer` alike, because a message typed while a turn is running arrives
// as a steer and must not be swallowed.
//
//   `ask-permission`       an `item/commandExecution/requestApproval` server
//                          request for `rm -rf build`. The turn stays open
//                          until the client answers — the tool does not run
//                          and the turn does not continue, which is the whole
//                          reason the approval broker exists. The answer is
//                          said back into the trace as
//                          `decision-was-<decision>` so a story can read what
//                          the *harness* was handed rather than what the phone
//                          drew for itself.
//   `ask-text`             an `item/tool/requestUserInput` posing one question
//                          with `options: null` — the shape this protocol
//                          uses when it wants words rather than a choice. The
//                          answer is said back into the trace as
//                          `text-answer-was: <words>`, and the bytes this side
//                          was handed are on the journal, keyed by the
//                          question's own id. The turn holds until the
//                          question has been answered.
//   `ask-secret`           the same question marked `isSecret: true`. The
//                          answer is acknowledged as `secret-answer-received`
//                          and its words are never said back: whether a real
//                          Codex echoes a secret answer inside a later
//                          `item/completed` is not measured on any version,
//                          and a fixture that echoed would be asserting
//                          against a behaviour nobody has established. The
//                          words are still on the journal, which is what lets
//                          a story show the secret arrived here before it
//                          claims the trace does not carry it.
//   `ask-three-questions`  an `item/tool/requestUserInput` posing three
//                          questions, every one with options — the ceiling this
//                          protocol states for itself ("prefer 1 and do not
//                          exceed 3"), and the shape a card draws a note box
//                          for. Each answer list is said back into the trace as
//                          `three-answers-were: <id>=… | <id>=… | <id>=…`, and
//                          the bytes this side was handed are on the journal
//                          keyed by question id — which is where a story can
//                          see whether a note arrived marked as a note or as an
//                          answer to the first question. The turn holds until
//                          the card is answered.
//   `ask-async`            a question *sent* rather than asked, the way
//                          `request_user_input_async` does from `codex-cli
//                          0.153`: one `agentMessage` carrying `delivery:
//                          "async"` and a `questions` list, with the question
//                          also rendered into its text as bullets. No server
//                          request is made and the turn simply ends. The
//                          operator's answer comes back as an ordinary message,
//                          and this side says its `Answer:` line back as
//                          `async-answer-was: <words>`.
//   `ask-a-person`         an `item/commandExecution/requestApproval` with
//                          `kind: "humanCommand"`: a command an administrator's
//                          managed rule holds for a person, in the shape Codex
//                          0.172.0 sent (ids, times and the directory
//                          neutral). Only a one-time decision is offered. The
//                          answer is said back as `decision-was-<decision>`.
//   `answer-withheld`      a finished `agentMessage` whose
//                          `moderation.display.mode` is `block`, the shape
//                          Codex 0.172.0 publishes for an answer moderation
//                          withheld. Its text must never reach the screen.
//   `ask-something-strange` a server request whose method this build has never
//                          heard of. The client is expected to refuse it with
//                          a JSON-RPC error carrying its id; whichever way it
//                          answers, the turn then finishes, which is the proof
//                          that nothing was left parked.
//   `withdraw-it`          withdraws the oldest outstanding server request with
//                          a `serverRequest/resolved` notification — the
//                          harness taking a question back, which is not the
//                          same event as anybody answering it — and finishes
//                          the turn.
//   `think-slowly`         starts an empty reasoning item and leaves the turn
//                          open: the model thinking, mid-thought.
//   `answer-with-a-table`  completes that reasoning item, answers with a
//                          markdown table and finishes the turn.
//   `answer-with-a-wide-table` the same, with a table too wide for a 320px
//                          bubble: its rows are a real directory listing's
//                          path, size and note columns.
//   `stay-busy`            a turn that starts, says so, and does not end. The
//                          clean way to have a running turn to steer without
//                          also having a card up; `finish-up` (or any steer)
//                          ends it.
//   `at-the-keyboard <tag>` appends a whole turn to this thread's history that
//                          this connection never emitted a single notification
//                          for — the operator carrying the session on at the
//                          keyboard while the tunnel was not watching. See
//                          "Thread history" below. The live answer is
//                          `arranged-held-turn <tag>`, which deliberately
//                          shares no phrase with the words the arranged turn
//                          carries, so a story asserting on those words cannot
//                          be reading the acknowledgement instead.
//
// Anything else is echoed as `echo: <text>` in a finished `agentMessage` and
// the turn completes.
//
// ## Thread history
//
// A resume returns the thread's turns, and this fixture used to return none:
// whether `thread/resume` carried history was unmeasured when it was written,
// and inventing it would have been an assumption quietly becoming a fact. It
// has since been measured twice against the installed `codex-cli 0.149.1`
// (on 24 August 2026, and the interrupted
// case on 26 August 2026), so the
// history is real here now, and reproduced in the shape those runs recorded:
//
//   - `result.thread.turns` on a **resume** only. `thread/start` was measured
//     to answer `"turns": []`, and a fresh thread has no history to give.
//   - Each turn is `{id, items, itemsView, status, startedAt, completedAt,
//     durationMs}` with `error: null` beside them, and `itemsView: "full"` —
//     what a short thread returns.
//   - **Turn times are in seconds**, not milliseconds (`startedAt:
//     1787768945`). The client multiplies. A fixture emitting milliseconds
//     would hide that conversion being wrong, and a wrong one files every
//     imported record in January 1970 at the top of the operator's transcript.
//   - **Items inside a resumed turn carry no time of their own** — only the
//     turn does — and their ids are **not** the ids the same items had in the
//     live stream: they are renumbered `item-1`, `item-2`, … across the whole
//     thread at resume time, exactly as measured. So a client that wrote a
//     cursor from a live item id finds nothing to match here, which is the
//     silent loss that property exists to expose. Live item ids are minted
//     past the end of the history for the same reason: within one thread's
//     life the two id spaces never accidentally coincide.
//   - Both sides of a turn are present: the operator's `userMessage` and
//     whatever the harness said. Live, this fixture emits no `item/started`
//     for the user's own message — the real server does, and closing that gap
//     would change what every existing story's screen shows, so it is left
//     alone and stated instead.
//
// The history is a file in the working directory (`HISTORY_PATH`), written as
// turns run and read at startup, because that is what makes it survive the
// thing the stories are about: a resident is SIGKILLed and picked back up in
// the same directory by a new process.
//
// **How a story arranges history it never witnessed.** The trigger word, not
// an environment variable: a story needs to say "this happened *while the
// tunnel was down*", and the environment is fixed when the stack boots, before
// any resident exists. A file the story wrote would need it to know the
// resident's own directory, which it learns only after the launch it would
// have had to precede. A trigger arrives at the exact moment the story chooses
// and needs nothing but the composer. What it arranges is a turn appended to
// the history *after* the turn carrying the trigger — with a turn id and item
// ids nothing on the wire ever saw — so the only route those words can reach a
// trace is a resume that read them out of history.
//
// ## Environment
//
//   `FAKE_CODEX_RESIDENT_KEY` stable resident identity from the test-only
//                           `fake-codex-launcher.mjs`. It keys both this
//                           thread and this working directory's history file,
//                           so same-directory residents remain independent and
//                           a pick-up receives the same identity.
//   `FAKE_CODEX_VERSION`    answer `initialize` with the production-shaped
//                           `userAgent` of that version (`tunel/<version>
//                           (…)`, as Codex names its client), and after
//                           `thread/started` send the `account/updated` with a
//                           `reason` that 0.172.0 was measured sending. Unset,
//                           the agent names this fixture and no such
//                           notification is sent.
//   `FAKE_CODEX_MODEL`      the model this thread reports, also listed by
//                           `model/list` as the default. Unset, `gpt-5-fake`.
//   `FAKE_CODEX_JOURNAL`    a file to append one JSON line to per message
//                           received. This is how a story reads what the
//                           client actually *sent* — in particular the
//                           `capabilities.optOutNotificationMethods` of its
//                           `initialize`, which is a claim about the delta
//                           stream that no record in the trace can settle.
import { appendFileSync, readFileSync, renameSync, writeFileSync } from 'node:fs';
import { execFileSync } from 'node:child_process';
import path from 'node:path';
import readline from 'node:readline';
import { fileURLToPath } from 'node:url';

const RESIDENT_KEY = process.env.FAKE_CODEX_RESIDENT_KEY || `pid-${process.pid}`;
const SAFE_RESIDENT_KEY = RESIDENT_KEY.replace(/[^A-Za-z0-9_-]/g, '_');
const THREAD_ID = `01a0-fake-codex-${SAFE_RESIDENT_KEY}`;
const JOURNAL = process.env.FAKE_CODEX_JOURNAL || '';
const CWD = process.cwd();
const FAKE_MCP_CALLER = fileURLToPath(new URL('./fake-mcp-call.mjs', import.meta.url));

/** A deterministic test-only barrier for the replacement's first registration.
 *  A story may set the file to `hold` before approving a write grant; this
 *  keeps the fake app-server from answering `thread/start` or `thread/resume`,
 *  which is the response the shim must receive before it can report its
 *  authenticated SessionStarted evidence. */
function waitForRegistrationGate() {
  const gatePath = process.env.FAKE_CODEX_SYNTHETIC_REGISTRATION_GATE;
  if (!gatePath) return;
  const deadline = Date.now() + 60_000;
  let announced = false;
  for (;;) {
    let state;
    try {
      state = readFileSync(gatePath, 'utf8').trim();
    } catch {
      return;
    }
    if (state !== 'hold') return;
    if (!announced) {
      writeFileSync(`${gatePath}.waiting`, `${process.pid}\n`);
      announced = true;
    }
    if (Date.now() >= deadline) {
      throw new Error('Fixture fake Codex registration gate exceeded its 60s bound');
    }
    Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 10);
  }
}

/** The model this thread is running, and the models it offers.
 *
 *  Measured shapes, not invented ones: `model/list` answers a
 *  `ModelListResponse` — `{ data: [Model], nextCursor }` — and each `Model`
 *  carries `id`, `displayName`, `hidden` and the rest
 *  (the installed
 *  build's own generated schema). `id` is the string `turn/start` takes as
 *  `model`, which is why the shim reports ids and never display names.
 *
 *  A hidden row is in the list deliberately. The shim drops rows marked
 *  `hidden`, and a fixture that offered none would let that filter be deleted
 *  with every story still green.
 *
 *  `FAKE_CODEX_MODEL_LIST` opts out, and both values reproduce a real server:
 *  `none` leaves `model/list` to the unknown-method branch below, which is
 *  what this fixture did before it knew the method at all and what an older
 *  app-server does; `unreadable` answers without a `data` array, the shape the
 *  shim writes `harness_model_list_unreadable` for. Either way the resident
 *  reports no list, and the control plane then refuses every switch — the
 *  empty-`pinned_signers` idiom, and the second of the two refusals the
 *  operator must be able to tell apart.
 *
 *  Two more serve the launch wheel's stories. `many` answers `MANY_IDS`
 *  visible and one hidden, enough rows that the wheel has to turn and that
 *  alphabetical order is not the order listed. `FAKE_CODEX_MODEL_LIST_FILE`
 *  names a file holding a JSON array of visible ids, read at **each**
 *  `model/list`, so a story can change what Codex offers while the stack runs:
 *  the control plane starts a fresh process for every check, and each reads
 *  the file as it stands. Unset, neither changes the list above. */
const MODEL_LIST_MODE = process.env.FAKE_CODEX_MODEL_LIST || 'answer';
const MODEL_LIST_FILE = process.env.FAKE_CODEX_MODEL_LIST_FILE || '';

/** `many`'s visible ids, deliberately not in alphabetical order. The first is
 *  the one this fixture runs by default, so a thread started with no model
 *  still runs a model the list offers. */
const MANY_IDS = ['gpt-5-fake', 'zeta-fake', 'beta-fake', 'omega-fake', 'delta-fake', 'kappa-fake'];

const visibleModel = (id) => ({
  id, model: id, displayName: id,
  description: 'A listed model.',
  hidden: false, isDefault: id === 'gpt-5-fake',
  defaultReasoningEffort: 'medium', supportedReasoningEfforts: [],
});

/** `FAKE_CODEX_MODEL`, when a story names one: reported by the thread and
 *  listed first as the default, so the sheet's now line and its wheel agree. */
const STORY_MODEL = process.env.FAKE_CODEX_MODEL || '';

const MODELS = [
  ...(STORY_MODEL ? [{ ...visibleModel(STORY_MODEL), isDefault: true }] : []),
  {
    id: 'gpt-5-fake', model: 'gpt-5-fake', displayName: 'GPT-5 Fake',
    description: 'The model this fixture runs by default.',
    hidden: false, isDefault: !STORY_MODEL,
    defaultReasoningEffort: 'medium', supportedReasoningEfforts: [],
  },
  {
    id: 'gpt-5-fake-mini', model: 'gpt-5-fake-mini', displayName: 'GPT-5 Fake Mini',
    description: 'A second offer, so a switch has somewhere to go.',
    hidden: false, isDefault: false,
    defaultReasoningEffort: 'low', supportedReasoningEfforts: [],
  },
  {
    id: 'internal-eval-fake', model: 'internal-eval-fake', displayName: 'Internal Eval',
    description: 'Marked hidden, so the shim must not offer it.',
    hidden: true, isDefault: false,
    defaultReasoningEffort: 'medium', supportedReasoningEfforts: [],
  },
];

/** What this thread reports it is running.
 *
 *  Moved by two things and only two, both of which are the real server's own
 *  doors: `model` on `thread/start` / `thread/resume` — how a stored choice is
 *  re-applied when a resident relaunches — and `model` on `turn/start`, which
 *  the installed build documents as an override for that turn and every turn
 *  after it. Nothing else names a model, which is why the shim has to treat an
 *  accepted `turn/start` as the confirmation of a switch. */
let currentModel = STORY_MODEL || 'gpt-5-fake';

/** `FAKE_CODEX_VERSION`: see "Environment" in the header. */
const VERSION = process.env.FAKE_CODEX_VERSION || '';

/** Where this thread's turn history is kept between processes.
 *
 *  Beside the rollout path this fixture advertises, and in the *working
 *  directory* rather than under `CODEX_HOME`, because that is the one thing a
 *  picked-up resident is guaranteed to have in common with the process that
 *  went down: `tunel-cp` relaunches a resident in its recorded directory, and
 *  the shim spawns the harness there. The test-only launcher passes a stable
 *  key derived from `--model-id`, which stays the same on pick-up and differs
 *  for residents sharing one directory. */
const HISTORY_PATH = path.join(CWD, `.codex-fake-history-${SAFE_RESIDENT_KEY}.json`);
const ROLLOUT_PATH = path.join(CWD, `.codex-fake-rollout-${SAFE_RESIDENT_KEY}.jsonl`);

/** Outstanding server→client requests, by the id this side minted. A request
 *  is removed when the client answers it or when a trigger withdraws it;
 *  `pendingTurn` is what to do once it is out of the way, because the turn it
 *  belongs to is blocked on it. */
const outstanding = new Map();
let nextRequestId = 1;
let nextItemId = 1;
let nextTurnId = 1;
/** The turn a steer must name. `null` between turns — and a steer arriving
 *  then is refused, which is the condition the client's own fallback exists
 *  for. */
let activeTurnId = null;

/** Every turn this thread has run, oldest first, as this side will hand them
 *  back on a resume. Each is `{id, startedAt, completedAt, durationMs, status,
 *  items}`; the items are kept with whatever ids they were emitted under and
 *  renumbered when they are handed back, which is what the real server does.
 *
 *  Read from disk at startup, so a process that picked a thread back up knows
 *  what the process before it did. */
let history = loadHistory();

/** Seconds since the epoch, which is the unit this protocol times turns in. */
const nowSec = () => Math.floor(Date.now() / 1000);

function loadHistory() {
  try {
    const turns = JSON.parse(readFileSync(HISTORY_PATH, 'utf8'));
    return Array.isArray(turns) ? turns : [];
  } catch {
    // Not there, or half written by a process that was killed. Either way this
    // thread has no history worth claiming, and a fixture that threw here
    // would fail the launch rather than the assertion.
    return [];
  }
}

/** Written whole or not at all, because this process is killed for a living.
 *  `writeFileSync` truncates before it writes, and a SIGKILL landing in that
 *  window leaves an empty file — which reads back as a thread with no history,
 *  which is precisely the answer a story about a held period must never get by
 *  accident. Measured: killing this fixture just after a write produced a
 *  zero-byte history often enough to see it in three runs. */
function saveHistory() {
  writeFileSync(`${HISTORY_PATH}.writing`, JSON.stringify(history));
  renameSync(`${HISTORY_PATH}.writing`, HISTORY_PATH);
}

const activeRecord = () => history.find((turn) => turn.id === activeTurnId);

/** Records one item into the turn that is running, keyed by the id it was
 *  emitted under so that a command traced twice — `inProgress`, then
 *  `completed` — is one item in the history and carries its final state, the
 *  way a thread's own history holds the item and not the notifications about
 *  it. */
function recordItem(item) {
  const turn = activeRecord();
  if (!turn) return;
  const at = turn.items.findIndex((seen) => seen.id !== undefined && seen.id === item.id);
  if (at >= 0) turn.items[at] = item;
  else turn.items.push(item);
  saveHistory();
}

/** Live, this fixture emits no
 *  notification for these; in history they are half of every turn. */
const userMessageItem = (text) => ({
  type: 'userMessage',
  clientId: null,
  content: [{ type: 'text', text, text_elements: [] }],
});

/** Renumbered on the way out rather than stored that way, because the point is
 *  that these are not the ids the live stream used — a client that kept a live
 *  id and expected to meet it again here has to find nothing. */
function historyTurns() {
  let nth = 0;
  return history.map((turn) => ({
    id: turn.id,
    items: turn.items.map((item) => ({ ...item, id: `item-${++nth}` })),
    itemsView: 'full',
    status: turn.status,
    error: null,
    startedAt: turn.startedAt,
    completedAt: turn.completedAt,
    durationMs: turn.durationMs,
  }));
}

// Both counters carry on from what the history already holds. Turn ids must
// never repeat — the client's bound for "everything up to here was watched
// live" is a turn id, and a repeat would make it name two different turns —
// and live item ids are minted past the end of the history so that the two id
// spaces cannot coincide within one thread's life, as they cannot on the real
// server.
for (const turn of history) {
  const n = Number(/^turn-(\d+)$/.exec(turn.id)?.[1] ?? 0);
  if (n >= nextTurnId) nextTurnId = n + 1;
  nextItemId += turn.items.length;
}

const send = (msg) => { process.stdout.write(JSON.stringify(msg) + '\n'); };

/** A reply to a client request. `{id, result}` — `jsonrpc` is omitted on this
 *  wire, exactly as the app-server README says and as the probe measured. */
const reply = (id, result) => send({ id, result });

/** An error reply. Measured: the id is serialized *after* `error`, which is
 *  how a first reading of the probe came to record that errors carried no id
 *  at all — the line was truncated for display before the field appeared.
 *  Emitting it in that order here is what keeps a client honest about
 *  correlating by id rather than by position. */
const replyError = (id, code, message) => send({ error: { code, message }, id });

const notify = (method, params) => send({ method, params, emittedAtMs: Date.now() });

const journal = (entry) => {
  if (!JOURNAL) return;
  // One line per message, with process, resident, and directory identity: a
  // stack may run several residents in one canonical workspace.
  appendFileSync(JOURNAL, JSON.stringify({ at: Date.now(), pid: process.pid, cwd: CWD, residentKey: RESIDENT_KEY, threadId: THREAD_ID, ...entry }) + '\n');
};

/** How many requests of `method` this stack's journal holds, this one
 *  included (it is journalled before it is answered). */
const journalCount = (method) => {
  if (!JOURNAL) return 0;
  let text = '';
  try { text = readFileSync(JOURNAL, 'utf8'); } catch { return 0; }
  return text.split('\n').filter((l) => l.includes(`"method":"${method}"`)).length;
};

/** The thread every reply about this thread carries. Fields this build sends
 *  that its own generated TypeScript does not list (`extra`, `historyMode`,
 *  `canAcceptDirectInput`) are here on purpose: measured on the wire, and a
 *  client that refuses unknown fields has to break on them here rather than
 *  in production. */
const threadValue = (withHistory = false) => ({
  id: THREAD_ID,
  extra: null,
  sessionId: THREAD_ID,
  forkedFromId: null,
  parentThreadId: null,
  preview: '',
  ephemeral: false,
  section: null,
  sectionEnteredAt: null,
  historyMode: 'legacy',
  modelProvider: 'openai',
  createdAt: Math.floor(Date.now() / 1000),
  updatedAt: Math.floor(Date.now() / 1000),
  recencyAt: null,
  status: { type: 'idle' },
  path: ROLLOUT_PATH,
  cwd: CWD,
  cliVersion: VERSION || '0.147.0',
  source: 'appServer',
  canAcceptDirectInput: true,
  threadSource: null,
  agentNickname: null,
  agentRole: null,
  gitInfo: null,
  name: null,
  // The thread's history, and only on a resume: measured, `thread/start`
  // answers `"turns": []` and a resume answers with every turn the thread has
  // run. See "Thread history" in the header for the shape and the units.
  turns: withHistory ? historyTurns() : [],
});

const agentMessageItem = (text) => ({
  type: 'agentMessage',
  id: `item-${nextItemId++}`,
  text,
  phase: null,
  memoryCitation: null,
});

const commandItem = (id, command, status) => ({
  type: 'commandExecution',
  id,
  pluginId: null,
  scriptPath: null,
  command,
  cwd: CWD,
  processId: null,
  source: 'agent',
  status,
  commandActions: [{ type: 'unknown', command }],
  aggregatedOutput: status === 'completed' ? 'done\n' : null,
  exitCode: status === 'completed' ? 0 : null,
  durationMs: status === 'completed' ? 12 : null,
});

// Each also lands in the running turn's history, because a thread's history is
// the items themselves and not the notifications about them: the same command
// traced twice is one item there, carrying whichever state it ended in.
const itemStarted = (item) => {
  recordItem(item);
  notify('item/started', {
    item, threadId: THREAD_ID, turnId: activeTurnId, startedAtMs: Date.now(),
  });
};
const itemCompleted = (item) => {
  recordItem(item);
  notify('item/completed', {
    item, threadId: THREAD_ID, turnId: activeTurnId, completedAtMs: Date.now(),
  });
};

/** Both are emitted because the client decides for itself which of the two it
 *  traces, and a fixture that only ever sent the completed one would make an
 *  untraced `item/started` untestable. */
const sayFinished = (text) => {
  const item = agentMessageItem(text);
  itemStarted(item);
  itemCompleted(item);
};

const runningTurnValue = () => ({
  id: activeTurnId, items: [], itemsView: 'full', status: 'inProgress',
  error: null, startedAt: Math.floor(Date.now() / 1000), completedAt: null, durationMs: null,
});

/** Recorded from the beginning rather than when it completes, so that a turn
 *  this process is killed in the middle of — which is what the tunnel's own
 *  stop does — is still in the history the next process reads, carrying the
 *  operator's prompt and nothing the model said. That is the measured shape of
 *  an interrupted turn. What this cannot reproduce is the status: a real
 *  server rewrites it to `interrupted` on the way down, and a SIGKILLed
 *  fixture writes nothing, so such a turn is left reading `inProgress` with a
 *  null `completedAt`. */
const startTurn = (prompt) => {
  activeTurnId = `turn-${nextTurnId++}`;
  history.push({
    id: activeTurnId,
    startedAt: nowSec(),
    completedAt: null,
    durationMs: null,
    status: 'inProgress',
    items: [userMessageItem(prompt)],
  });
  saveHistory();
  return activeTurnId;
};

/** Deliberately emitted *after*
 *  the reply to `turn/start`: the ordering of these two was never measured —
 *  no turn was ever run against the real server, because one costs the
 *  operator's credit — so it follows the pattern that *was* measured in the
 *  two places it could be, where `initialize` and `thread/start` are each
 *  answered before their consequent notification arrives. */
const announceTurn = () => notify('turn/started', { threadId: THREAD_ID, turn: runningTurnValue() });

/** Cumulative across the whole thread, unlike `last` below — kept growing
 *  turn over turn so a story can prove a client reading `total` would
 *  misread a healthy session as overflowing. Seeded above zero, not at it, so
 *  `total` and `last` already differ on this thread's very first turn rather
 *  than only from the second one on. See "Context usage and compaction" in
 *  the header for what is and is not measured here. */
let cumulativeTokens = 12_000;

const tokenBreakdown = (totalTokens) => ({
  totalTokens, inputTokens: totalTokens, cachedInputTokens: 0,
  cacheWriteInputTokens: 0, outputTokens: 0, reasoningOutputTokens: 0,
});

/** `thread/tokenUsage/updated` for one operator turn. `last` is fixed and
 *  independent of the ever-growing `total`, so a story can prove the shim
 *  reads `last` and never `total` — the property the design turns on. */
function emitTokenUsage(turnId) {
  const last = Number(process.env.FAKE_CODEX_TOKEN_LAST || 8000);
  cumulativeTokens += last;
  const noWindow = process.env.FAKE_CODEX_NO_CONTEXT_WINDOW === '1';
  notify('thread/tokenUsage/updated', {
    threadId: THREAD_ID,
    turnId,
    tokenUsage: {
      total: tokenBreakdown(cumulativeTokens),
      last: tokenBreakdown(last),
      modelContextWindow: noWindow ? null : Number(process.env.FAKE_CODEX_CONTEXT_WINDOW || 272000),
    },
  });
}

const completeTurn = (status = 'completed') => {
  if (activeTurnId === null) return;
  const id = activeTurnId;
  // Closed in the history before the notification goes out, so that the turn a
  // client is told about is the turn this side would hand back on a resume.
  const record = activeRecord();
  if (record) {
    record.status = status;
    record.completedAt = nowSec();
    record.durationMs = 20;
    saveHistory();
  }
  // Cleared before the notification goes out, not after: the client learns the
  // turn is over from this line, and anything it sends in response must not be
  // able to name a turn this side still thinks is running.
  activeTurnId = null;
  notify('turn/completed', {
    threadId: THREAD_ID,
    turn: { id, items: [], itemsView: 'full', status, error: null, startedAt: null, completedAt: Math.floor(Date.now() / 1000), durationMs: 20 },
  });
};

/** A turn that raised two questions is blocked on both of them, and the one
 *  answered first does not release it. Completing regardless would leave the
 *  second answer arriving into a thread with no active turn — the items it
 *  produced would be recorded against nothing, and a story about a card
 *  answered while another was on screen would be measuring that instead of
 *  what it meant to. */
const completeTurnWhenIdle = (status = 'completed') => {
  if (outstanding.size === 0) completeTurn(status);
};

/** Puts a question to the client and blocks the turn on it. `onAnswer` runs
 *  when the client replies — either way, result or error, because a client
 *  that refuses a request it does not understand has still answered it. */
const askClient = (method, params, onAnswer) => {
  const id = nextRequestId++;
  outstanding.set(id, { method, onAnswer });
  send({ id, method, params });
  return id;
};

const textOf = (params) => (Array.isArray(params?.input) ? params.input : [])
  .map((piece) => (piece && typeof piece.text === 'string' ? piece.text : ''))
  .join(' ');

const KEYBOARD_TRIGGER = 'at-the-keyboard';

/** Appends a turn to this thread's history that this connection never emitted
 *  a notification for: the session carried on at a keyboard while the tunnel
 *  was not watching.
 *
 *  It stands last in the history, after the turn that asked for it — where a
 *  turn done while the resident was down belongs, and where a bound naming the
 *  last turn the tunnel watched leaves it. Its turn id is minted here and its
 *  items are given ids only on the way out of a resume, so neither has been on
 *  a wire when this returns: "these words could only have come from the
 *  history" is then a fact rather than a hope. */
function arrangeKeyboardTurn(tag) {
  const at = nowSec();
  history.push({
    id: `turn-${nextTurnId++}`,
    startedAt: at,
    // A finished turn, times and all. The times are written once and never
    // rewritten: a turn whose time moved on every resume would be new to any
    // cursor that compares times, and a story about a duplicate would then be
    // measuring this fixture rather than the client.
    completedAt: at,
    durationMs: 1000,
    status: 'completed',
    items: [
      userMessageItem(`at the keyboard I said: ${tag}`),
      { type: 'agentMessage', text: `at the keyboard I answered: ${tag}`, phase: 'final_answer', memoryCitation: null },
    ],
  });
  saveHistory();
}

/** `options: null`, written out literally, is the whole reason this lives in
 *  the fixture rather than in a hand-made card: it is the *protocol's* way of
 *  saying a question has no choices, and it never reaches a phone — the
 *  adapter flattens an absent list to an empty one, and the app refuses a
 *  non-array `options` outright. A fixture built against the card with a
 *  literal `null` in it would draw no card at all and would be testing
 *  nothing; a fixture built against the card with `[]` would be handing the
 *  projection its own output. This hands the adapter what the server sends.
 *
 *  `isSecret` is the same field the control plane reads when it decides
 *  whether the answer may be written into the trace, so the two halves of
 *  secrecy — the field that does not echo and the record that is not written
 *  — are both downstream of this one flag.
 *
 *  The turn is left open: this side is blocked on the answer, which is what
 *  makes a question a question rather than an announcement. */
function askForWords(secret) {
  const questionId = secret ? 'q-secret' : 'q-note';
  askClient('item/tool/requestUserInput', {
    threadId: THREAD_ID,
    turnId: activeTurnId,
    itemId: `item-${nextItemId++}`,
    isBlocking: true,
    questions: [{
      id: questionId,
      header: secret ? 'Deploy token' : 'Release note',
      question: secret ? 'Paste the deploy token' : 'What should the release note say?',
      isOther: true,
      isSecret: secret,
      options: null,
    }],
  }, (answer) => {
    const words = answer.result?.answers?.[questionId]?.answers ?? [];
    if (secret) {
      // Acknowledged, never repeated. The words are on the journal — which is
      // this fixture's own record of what it was handed and is not the
      // tunnel's trace — so a story can establish the secret arrived before
      // it asserts the trace does not carry it, without this side being the
      // reason the trace is clean.
      sayFinished('secret-answer-received');
    } else {
      // Said back whole, so a story can read the sentence off the harness's
      // own account of it as well as off the journal. Joined with a separator
      // that is not `, `: a reply cut at its commas would otherwise rejoin
      // here into the sentence that was typed, and the splitting this exists
      // to catch would be invisible.
      sayFinished(`text-answer-was: ${words.join(' | ')}`);
    }
    completeTurnWhenIdle();
  });
}

/** Named here so the
 *  say-back below and a story reading the journal are talking about the same
 *  slots. */
const THREE_QUESTION_IDS = ['q-db', 'q-when', 'q-pool'];

/** This is the card a note box exists for. The answer channel carries one
 *  joined string for the whole card with nothing in it saying which question a
 *  typed piece belongs to, so a card like this one offered nowhere to write
 *  anything at all — a field per question would have invited an answer that
 *  silently reached the wrong one. Three rather than two because this
 *  protocol's own schema says "prefer 1 and do not exceed 3", and the one
 *  request that was ever recorded asked three.
 *
 *  Every question carries an id, so a story reading the journal can tell which
 *  slot each string landed in — which is the whole of the assertion, and the
 *  half no screen can show.
 *
 *  The turn is left open: this side is blocked on the answer. */
function askThreeQuestions() {
  askClient('item/tool/requestUserInput', {
    threadId: THREAD_ID,
    turnId: activeTurnId,
    itemId: `item-${nextItemId++}`,
    isBlocking: true,
    questions: [
      {
        id: THREE_QUESTION_IDS[0], header: 'Store', question: 'Which database?',
        isOther: false, isSecret: false,
        options: [
          { label: 'Postgres', description: 'The one already running' },
          { label: 'SQLite', description: 'A file on disk' },
        ],
      },
      {
        id: THREE_QUESTION_IDS[1], header: 'Timing', question: 'Migrate now?',
        isOther: false, isSecret: false,
        options: [
          { label: 'Yes', description: 'Before the next deploy' },
          { label: 'Later', description: 'After the freeze' },
        ],
      },
      {
        id: THREE_QUESTION_IDS[2], header: 'Pool', question: 'Connection pooling?',
        isOther: false, isSecret: false,
        options: [
          { label: 'On', description: 'Pool connections' },
          { label: 'Off', description: 'One per request' },
        ],
      },
    ],
  }, (answer) => {
    const answers = answer.result?.answers ?? {};
    // Joined with separators that are not `", "`, for the same reason the
    // single-question say-back is: a string cut at its commas would otherwise
    // rejoin here into the sentence that was typed, and the splitting this
    // exists to catch would be invisible.
    const said = THREE_QUESTION_IDS
      .map((id) => `${id}=${(answers[id]?.answers ?? []).join(' / ')}`)
      .join(' | ');
    sayFinished(`three-answers-were: ${said}`);
    completeTurnWhenIdle();
  });
}

/** What the operator's words mean to this fixture, whether they arrived as the
 *  prompt of a new turn or as a steer into a running one. */
/** The reasoning item a `think-slowly` turn is in the middle of, until the
 *  next message ends it. */
let thinkingItem = null;

function handleUserText(text) {
  if (text.includes('think-slowly')) {
    // The model thinking and saying nothing yet: an empty reasoning item, as
    // codex-cli 0.163.0 starts one (captured 20 October 2026,
    // `pwa/test/fixtures/harness-2026-10-20/trace-records.jsonl`). The turn
    // stays open; the next message, a steer, ends the thought and answers.
    thinkingItem = { type: 'reasoning', id: `rs_${nextItemId++}`, summary: [], content: [] };
    itemStarted(thinkingItem);
    return;
  }
  if (text.includes('answer-with-a-table')) {
    if (thinkingItem !== null) { itemCompleted(thinkingItem); thinkingItem = null; }
    sayFinished('| File | Kind |\n|---|---|\n| data.csv | CSV data file |\n| run.sh | Shell script |\n\n**There are 2 files.**');
    completeTurn();
    return;
  }
  if (text.includes('answer-with-a-wide-table')) {
    if (thinkingItem !== null) { itemCompleted(thinkingItem); thinkingItem = null; }
    sayFinished('| Path | Size | Modified | Note |\n|---|---|---|---|\n| crates/tunel-cp/src/daemon/commands.rs | 148230 bytes | 2026-10-19 14:02 | signed command handlers |\n| pwa/src/views/settings.ts | 31877 bytes | 2026-10-20 09:41 | settings screen |\n\n**There are 2 files.**');
    completeTurn();
    return;
  }
  if (text.includes('fixture:request-access')) {
    let result;
    try {
      const dir = process.env.FAKE_CODEX_SYNTHETIC_GRANT_PATH;
      if (!dir) throw new Error('Fixture grant directory is not configured');
      result = execFileSync(process.execPath, [FAKE_MCP_CALLER, 'request_access', JSON.stringify({
        path: dir,
        reason: 'Fixture deterministic write-access registration test',
      })], { encoding: 'utf8', timeout: 40000 }).trim();
    } catch (error) {
      result = `error: ${error.stderr?.toString().trim() || error.message}`;
    }
    sayFinished(`fixture access result ${result}`);
    completeTurn();
    return;
  }

  if (text.includes('fixture:coordinator-roundtrip')) {
    const call = (tool, args) => {
      const raw = execFileSync(process.execPath, [FAKE_MCP_CALLER, tool, JSON.stringify(args)], {
        encoding: 'utf8', timeout: 40000,
      });
      const outer = JSON.parse(raw);
      const resultText = outer.response?.result?.content?.[0]?.text;
      if (typeof resultText !== 'string') throw new Error(`MCP ${tool} returned no structured response`);
      return JSON.parse(resultText);
    };
    let result;
    try {
      // The child is a Claude resident, which never confirms it read a
      // message: the honest answer is `delivered`, with the sentence saying
      // so, and it must come at once rather than after the outcome deadline.
      const delivered = (response) => response.status === 'coordinator_message'
        && response.outcome === 'delivered'
        && response.detail === 'delivered to the session; Claude does not confirm it read it';
      const first = call('send_message', {
        to: 'delegated-child', text: 'Fixture coordinator message: begin reply exchange',
      });
      if (!delivered(first) || !first.exchange_id) {
        throw new Error(`coordinator message was not delivered: ${JSON.stringify(first)}`);
      }
      const forwarded = call('send_message', {
        to: 'delegated-child', text: `fixture:reply-exchange:${first.exchange_id}`,
      });
      if (!delivered(forwarded)) {
        throw new Error(`exchange id was not delivered to the child: ${JSON.stringify(forwarded)}`);
      }
      result = `fixture coordinator exchange=${first.exchange_id} message=${first.message_id}`;
    } catch (error) {
      result = `error: ${error.stderr?.toString().trim() || error.message}`;
    }
    sayFinished(result);
    completeTurn();
    return;
  }

  if (text.includes('fixture:spawn-child')) {
    let result;
    try {
      const dir = process.env.FAKE_CODEX_SYNTHETIC_CHILD_DIR;
      if (!dir) throw new Error('Fixture child directory is not configured');
      result = execFileSync(process.execPath, [FAKE_MCP_CALLER, 'launch_resident', JSON.stringify({
        name: 'delegated-child', harness: 'claude-code', dir, prompt: 'Fixture independent child',
      })], { encoding: 'utf8', timeout: 40000 }).trim();
    } catch (error) {
      result = `error: ${error.stderr?.toString().trim() || error.message}`;
    }
    sayFinished(`fixture spawn result ${result}`);
    completeTurn();
    return;
  }

  // First, because the answer repeats the question it answers and a question
  // may quote any trigger word below.
  if (text.includes('[tunel] The operator answered')) {
    const answer = /^Answer: (.*)$/m.exec(text)?.[1] ?? '(none)';
    sayFinished(`async-answer-was: ${answer}`);
    completeTurn();
    return;
  }

  if (text.includes('ask-async')) {
    const item = {
      ...agentMessageItem('Which database?\n- Postgres\n- SQLite'),
      phase: 'final_answer',
      delivery: 'async',
      questions: [{ title: 'Which database?', options: ['Postgres', 'SQLite'] }],
    };
    itemStarted(item);
    itemCompleted(item);
    completeTurn();
    return;
  }

  if (text.includes(KEYBOARD_TRIGGER)) {
    const tag = text.slice(text.indexOf(KEYBOARD_TRIGGER) + KEYBOARD_TRIGGER.length).trim();
    // Arranged *before* the acknowledgement is said, and that order is the
    // whole reliability of it: a story stops the resident once it has seen the
    // acknowledgement on screen, and a stop is a SIGKILL. Written afterwards,
    // the history would be a race between this process finishing its work and
    // the operator's thumb — and the story would fail as a pick-up that
    // carried nothing, which reads exactly like the defect it is meant to
    // catch. Said afterwards, the acknowledgement is evidence the history is
    // already on disk.
    //
    // It still lands after the running turn in the history, because the
    // running turn's record is already in the array; closing a turn below
    // rewrites it in place and moves nothing.
    arrangeKeyboardTurn(tag);
    sayFinished(`arranged-held-turn ${tag}`);
    completeTurn();
    return;
  }

  if (text.includes('withdraw-it')) {
    const [id, entry] = outstanding.entries().next().value ?? [];
    if (id !== undefined) {
      outstanding.delete(id);
      // The harness taking a question back. Nobody answered it and nobody
      // missed it, which is why this is its own event and not an expiry.
      notify('serverRequest/resolved', { threadId: THREAD_ID, requestId: id });
      sayFinished(`withdrew-request ${entry.method}`);
    } else {
      sayFinished('withdrew-request none-outstanding');
    }
    completeTurn();
    return;
  }

  if (text.includes('ask-three-questions')) {
    askThreeQuestions();
    return;
  }

  // Checked before `ask-permission` only because a story sends them in that
  // order; the triggers name different words and cannot both match.
  if (text.includes('ask-secret')) {
    askForWords(true);
    return;
  }

  if (text.includes('ask-text')) {
    askForWords(false);
    return;
  }

  if (text.includes('ask-permission')) {
    const itemId = `item-${nextItemId++}`;
    itemStarted(commandItem(itemId, 'rm -rf build', 'inProgress'));
    askClient('item/commandExecution/requestApproval', {
      threadId: THREAD_ID,
      turnId: activeTurnId,
      itemId,
      startedAtMs: Date.now(),
      approvalId: null,
      environmentId: null,
      reason: 'the command writes outside the workspace',
      command: 'rm -rf build',
      cwd: CWD,
      commandActions: [{ type: 'unknown', command: 'rm -rf build' }],
      // Offered so a client can be seen *not* to pass them on: the operator
      // chose session-scoped allowances only, and a tap must never write a
      // durable rule into their execpolicy.
      proposedExecpolicyAmendment: { rules: ['prefix_rule(pattern=["rm"], decision="allow")'] },
      proposedNetworkPolicyAmendments: [{ host: 'example.com', action: 'allow' }],
    }, (answer) => {
      const decision = answer.error
        ? `error:${answer.error.message}`
        : JSON.stringify(answer.result?.decision ?? null).replace(/"/g, '');
      const ran = decision === 'accept' || decision === 'acceptForSession';
      itemCompleted(commandItem(itemId, 'rm -rf build', ran ? 'completed' : 'declined'));
      sayFinished(`decision-was-${decision}`);
      // Unchanged for a turn that raised only this question — which is every
      // story that predates the free-text one — and the difference matters
      // only where a second question is still outstanding.
      completeTurnWhenIdle();
    });
    return;
  }

  if (text.includes('ask-a-person')) {
    const itemId = `item-${nextItemId++}`;
    const command = "/bin/bash -lc 'git push origin main'";
    itemStarted(commandItem(itemId, command, 'inProgress'));
    askClient('item/commandExecution/requestApproval', {
      kind: 'humanCommand',
      threadId: THREAD_ID,
      turnId: activeTurnId,
      itemId,
      startedAtMs: Date.now(),
      approvalId: `approval-${itemId}`,
      environmentId: 'local',
      reason: `\`${command}\` requires human approval: A person must approve every push.`,
      command,
      cwd: CWD,
      commandActions: [{ type: 'unknown', command: 'git push origin main' }],
      availableDecisions: ['accept', 'decline', 'cancel'],
    }, (answer) => {
      const decision = answer.error
        ? `error:${answer.error.message}`
        : JSON.stringify(answer.result?.decision ?? null).replace(/"/g, '');
      itemCompleted(commandItem(itemId, command, decision === 'accept' ? 'completed' : 'declined'));
      sayFinished(`decision-was-${decision}`);
      completeTurnWhenIdle();
    });
    return;
  }

  if (text.includes('answer-withheld')) {
    const item = {
      ...agentMessageItem('Words moderation withheld from the operator.'),
      moderation: { moderated: true, display: { version: 1, mode: 'block', reason: { kind: 'cyber' } } },
    };
    itemStarted(item);
    itemCompleted(item);
    completeTurn();
    return;
  }

  if (text.includes('ask-something-strange')) {
    // A server request of a method this build has no projection for. A Codex
    // upgrade adding one is a real possibility, and every one of those would
    // park the turn forever if the client did not answer it here and now —
    // there is no pending entry for it, so no expiry can rescue it either.
    askClient('item/somethingNew/requestApproval', {
      threadId: THREAD_ID, turnId: activeTurnId, itemId: `item-${nextItemId++}`,
    }, (answer) => {
      const how = answer.error ? `refused:${answer.error.message}` : 'answered';
      sayFinished(`strange-request-${how}`);
      completeTurn();
    });
    return;
  }

  if (text.includes('stay-busy')) {
    sayFinished('working on it');
    return; // The turn stays open. `finish-up`, or any steer, ends it.
  }

  sayFinished(`echo: ${text}`);
  completeTurn();
}

function onRequest(id, method, params) {
  switch (method) {
    case 'initialize': {
      reply(id, {
        userAgent: VERSION
          ? `tunel/${VERSION} (Ubuntu 24.4.0; x86_64) unknown (tunel; ${VERSION})`
          : 'fake-codex/0.147.0 (walkthrough) unknown',
        codexHome: process.env.CODEX_HOME || `${CWD}/.codex-fake-home`,
        platformFamily: 'unix',
        platformOs: 'linux',
      });
      // Measured: both of these arrive immediately after the reply, before
      // anything asks for them. Reproduced here so a client that reads the
      // next line as its own reply fails in the walkthrough rather than on the
      // operator's server.
      notify('configWarning', {
        summary: 'Project-local config, hooks, and exec policies are disabled until the project is trusted.',
        details: null,
      });
      notify('remoteControl/status/changed', {
        status: 'disabled', serverName: 'walkthrough', installationId: 'fake-install', environmentId: null,
      });
      return;
    }
    case 'thread/start':
    case 'thread/resume': {
      waitForRegistrationGate();
      // Only a resume carries the thread's turns. Measured: `thread/start`
      // answers `"turns": []`, and it is answering about a thread that has
      // just come into existence.
      const withHistory = method === 'thread/resume';
      // A launch or a pick-up carrying a stored choice: the schema takes the
      // same optional `model` on both, and this is the route a model chosen
      // from the phone comes back through after a stop.
      if (typeof params?.model === 'string' && params.model.length > 0) currentModel = params.model;
      reply(id, {
        thread: threadValue(withHistory),
        model: currentModel,
        modelProvider: 'openai',
        serviceTier: null,
        cwd: CWD,
        instructionSources: [],
        approvalPolicy: params?.approvalPolicy ?? 'on-request',
        approvalsReviewer: 'user',
        // The fake-host walkthrough uses the explicitly synthetic
        // ChildLauncher authority attestation and reports the resolved shape
        // the real adapter consumes. Ordinary fixture runs keep their prior
        // unmeasured placeholder; this branch is never live Codex evidence.
        sandbox: process.env.TUNEL_TEST_SYNTHETIC_AUTHORITY === '1'
          ? { type: 'dangerFullAccess' }
          : params?.sandbox ?? 'workspace-write',
        reasoningEffort: null,
      });
      // Measured: the reply lands first and the notification follows.
      notify('thread/started', { thread: threadValue(withHistory) });
      // 0.172.0 adds `reason` to this routine account notice, measured a few
      // lines after `thread/started`.
      if (VERSION) {
        notify('account/updated', { authMode: 'chatgpt', planType: 'prolite', reason: 'workspaceRoutingReady' });
      }
      return;
    }
    case 'turn/start': {
      // The one door a switch takes in a running resident. A mid-turn message
      // leaves by `turn/steer`, whose params carry no model at all, so the
      // turn that applies a choice can be later than the next thing the
      // operator says.
      if (typeof params?.model === 'string' && params.model.length > 0) currentModel = params.model;
      startTurn(textOf(params));
      // Answered as soon as the turn exists rather than when it ends: that is
      // what `TurnStartResponse` describes, though the timing itself is not
      // measured.
      reply(id, { turn: runningTurnValue() });
      announceTurn();
      emitTokenUsage(activeTurnId);
      handleUserText(textOf(params));
      return;
    }
    case 'turn/steer': {
      const expected = params?.expectedTurnId;
      if (typeof expected !== 'string' || expected.length === 0) {
        // Required on `TurnSteerParams`. Refusing its absence is the point of
        // this fixture existing rather than a permissive stub: a client that
        // omitted it would otherwise pass here and fail on every real steer.
        replyError(id, -32602, 'expectedTurnId is required on turn/steer');
        return;
      }
      if (activeTurnId === null || expected !== activeTurnId) {
        replyError(id, -32600, 'expectedTurnId does not match the active turn');
        return;
      }
      reply(id, { turnId: activeTurnId });
      // Measured: steered words appear as a `userMessage` item *inside* the
      // running turn, so that is where the history keeps them.
      recordItem({ ...userMessageItem(textOf(params)), id: `item-${nextItemId++}` });
      handleUserText(textOf(params));
      return;
    }
    case 'turn/interrupt': {
      reply(id, {});
      completeTurn('interrupted');
      return;
    }
    case 'thread/compact/start': {
      reply(id, {});
      // Run as a turn — see "Context usage and compaction" in the header for
      // what is measured here and what is assumed. The item type is the one
      // measured fact; the rest (notification order, that it always
      // succeeds) is not.
      activeTurnId = `turn-${nextTurnId++}`;
      history.push({
        id: activeTurnId, startedAt: nowSec(), completedAt: null,
        durationMs: null, status: 'inProgress', items: [],
      });
      saveHistory();
      announceTurn();
      itemCompleted({ type: 'contextCompaction', id: `item-${nextItemId++}` });
      completeTurn();
      return;
    }
    case 'account/rateLimits/read': {
      // The control plane's usage check, measured shape
      // (`crates/tunel-cp/tests/fixtures/usage/codex-rate-limits-*.json`): the
      // weekly window is told apart by its length, never by its slot, and on
      // this account there is no 5-hour window. The share used goes up by one
      // with every check this stack has seen — counted off the journal, which
      // is shared by every process of the stack — so a story can tell a new
      // reading from the one before it.
      const asks = journalCount('account/rateLimits/read');
      reply(id, {
        rateLimits: {
          limitId: 'codex', limitName: null,
          primary: { usedPercent: 3 + asks, windowDurationMins: 10080, resetsAt: 1793350000 },
          secondary: null,
          credits: null, individualLimit: null, spendControlReached: null,
          planType: 'plus', rateLimitReachedType: null,
        },
      });
      return;
    }
    case 'model/list': {
      // Opting out answers exactly as the unknown-method branch below does
      // rather than answering something empty: a server that does not know the
      // method and a server that answers with no models are different facts,
      // and the first is what an app-server older than this feature actually
      // is. Spelled out rather than reached by falling through, because a
      // `break` inside a case block leaves the switch and would answer
      // nothing at all — and silence here is a third thing again.
      if (MODEL_LIST_MODE === 'none') {
        replyError(id, -32600, `Invalid request: unknown method ${method}`);
        return;
      }
      if (MODEL_LIST_MODE === 'unreadable') {
        reply(id, { nextCursor: null });
        return;
      }
      if (MODEL_LIST_FILE) {
        const ids = JSON.parse(readFileSync(MODEL_LIST_FILE, 'utf8'));
        reply(id, { data: [...ids.map(visibleModel), ...MODELS.filter((m) => m.hidden)], nextCursor: null });
        return;
      }
      if (MODEL_LIST_MODE === 'many') {
        reply(id, { data: [...MANY_IDS.map(visibleModel), ...MODELS.filter((m) => m.hidden)], nextCursor: null });
        return;
      }
      reply(id, { data: MODELS, nextCursor: null });
      return;
    }
    default:
      // Measured shape: an unknown method is answered with `-32600` carrying
      // its own id. Never silence — silence is reserved for the one case the
      // real server is silent about, below.
      replyError(id, -32600, `Invalid request: unknown method ${method}`);
  }
}

// The arguments this process was started with, as the first line it writes.
// A `-c` override is accepted in silence by the real server, so the argv is the
// only place a story can see which overrides a resident was given (the Ollama
// provider and its served context window among them).
journal({ argv: process.argv.slice(2) });

readline.createInterface({ input: process.stdin }).on('line', (line) => {
  const trimmed = line.trim();
  if (trimmed.length === 0) return;
  let msg;
  try {
    msg = JSON.parse(trimmed);
  } catch {
    // Measured: a malformed line draws no reply at all. A client blocking on
    // one has nothing to wait for, which is why every request it sends needs
    // its own deadline. Reproducing the silence is the only way a story can
    // show that the deadline works.
    journal({ unreadable: trimmed.slice(0, 200) });
    return;
  }

  if (msg.method !== undefined && msg.id !== undefined) {
    journal({
      method: msg.method,
      id: msg.id,
      params: msg.params ?? null,
      ...(msg.method === 'thread/resume' ? { historyTurnCount: history.length } : {}),
    });
    onRequest(msg.id, msg.method, msg.params ?? {});
    return;
  }
  if (msg.method !== undefined) {
    // A client notification — `initialized`, and anything else it chooses to
    // tell this side. Recorded and not answered: a notification has no id and
    // an answer to it would correlate with nothing.
    journal({ method: msg.method, params: msg.params ?? null });
    return;
  }
  // Otherwise it is this side's own question coming back, answered or refused.
  journal({ answerTo: msg.id, result: msg.result ?? null, error: msg.error ?? null });
  const entry = outstanding.get(msg.id);
  if (!entry) return; // an answer to a request already withdrawn, or never sent
  outstanding.delete(msg.id);
  entry.onAnswer({ result: msg.result, error: msg.error });
}).on('close', () => {
  // stdin ended: the shim is gone, and there is nothing left to say. Exiting
  // rather than parking is what keeps a torn-down story from leaving a process
  // behind on the developer's machine.
  process.exit(0);
});
