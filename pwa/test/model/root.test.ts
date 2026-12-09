import { test, expect } from 'vitest';
import { INSTALLED_VISIBLE_MS } from '../../src/model/deploy.js';
import {
  displaySafe, commandLine, folderLine, rootResultSentence, initialRoot, rootCardReceived, rootResultReceived,
  rootNotSent, rootApproving, rootPinFailed, rootSent, rootDeclining, rootSendFailed, rootResultTone, rootResultDrawn, rootResultExpired,
  rootCardExpired, rootUnanswered, UPDATER_REFUSAL_WORDS, rootNoKey, rootResultDismissed, ROOT_DONE_KEEP, type RootResult,
} from '../../src/model/root.js';

// Quote arguments that could obscure boundaries or characters. Escape
// invisible characters as `\uXXXX`.
// Mutation: dropping the `\uXXXX`
// branch leaves the bidi override, the zero-width space and the controls raw,
// and the first, fourth and fifth rows fail.
test.each([
  ['apt-get', 'apt-get'],
  ['--flag=x/y', '--flag=x/y'],
  ['café', 'café'],
  ['', '""'],
  ['a b', '"a b"'],
  ['say "hi"', '"say \\"hi\\""'],
  ['back\\slash', '"back\\\\slash"'],
  ['line\nbreak', '"line\\u000abreak"'],
  ['tab\there', '"tab\\u0009here"'],
  ['\u0001ctl', '"\\u0001ctl"'],
  ['rtl\u202eoverride', '"rtl\\u202eoverride"'],
  ['zero\u200bwidth', '"zero\\u200bwidth"'],
  ['sep\u2028line', '"sep\\u2028line"'],
  ['para\u2029graph', '"para\\u2029graph"'],
  ['nb\u00a0sp', '"nb\\u00a0sp"'],
  ['/srv/a b', '"/srv/a b"'],
  ['/srv/a  b', '"/srv/a \\u0020b"'],
  ['a   b', '"a \\u0020\\u0020b"'],
  ['  lead', '" \\u0020lead"'],
  ['trail ', '"trail "'],
  ['wide\u3000space', '"wide\\u3000space"'],
  ['filler\u3164', '"filler\\u3164"'],
  ['cgj\u034fx', '"cgj\\u034fx"'],
  ['vs\ufe0f', '"vs\\ufe0f"'],
  ['vs\ufe00', '"vs\\ufe00"'],
  ['tag\u{e0041}', '"tag\\udb40\\udc41"'],
])('displaySafe(%j) is %s', (input, shown) => {
  expect(displaySafe(input)).toBe(shown);
});

test('a quoted form always reads back as the raw text', () => {
  for (const s of ['', 'a b', 'x\u202ey', 'q"\\', '\n\t\u0001', 'tag\u{e0041}', '\u00a0\u3000\u3164\u034f\ufe0f']) {
    const shown = displaySafe(s);
    expect(JSON.parse(shown)).toBe(s);
    expect(shown).not.toMatch(/[\p{Cc}\p{Cf}\p{Zl}\p{Zp}\p{Default_Ignorable_Code_Point}]|(?! )\p{Zs}/u);
  }
});

test('the command and folder lines join displaySafe pieces', () => {
  expect(commandLine(['sh', '-c', 'echo a\u202eb', ''])).toBe('sh -c "echo a\\u202eb" ""');
  expect(folderLine('/srv/x')).toBe('in /srv/x');
  expect(folderLine('/srv/odd dir')).toBe('in "/srv/odd dir"');
});

const result = (r: Partial<RootResult>): RootResult => ({ request_id: 'rr-1', outcome: 'ran', message: '', ...r });

test('each outcome has its fixed sentence', () => {
  expect(rootResultSentence(result({ exit_code: 0 }))).toBe('Ran as root. Exit status 0.');
  expect(rootResultSentence(result({ exit_code: 3 }))).toBe('Ran as root. Exit status 3.');
  expect(rootResultSentence(result({ outcome: 'declined' }))).toBe('Declined.');
  expect(rootResultSentence(result({ outcome: 'expired' }))).toBe('No answer. It expired.');
  expect(rootResultSentence(result({ outcome: 'withdrawn' }))).toBe('The resident stopped waiting. Nothing ran.');
  expect(rootResultSentence(result({ outcome: 'refused', message: 'Not run: a deploy is being installed.' })))
    .toBe(UPDATER_REFUSAL_WORDS['Not run: a deploy is being installed.']);
  expect(rootResultSentence(result({ outcome: 'refused', message: 'no updater is set up on this computer' })))
    .toBe(UPDATER_REFUSAL_WORDS['Not run: no updater is set up on this computer.']);
  expect(rootResultSentence(result({ outcome: 'refused', message: 'Not run: the updater is busy' })))
    .toBe('Not run: the updater is busy.');
  expect(rootResultSentence(result({ outcome: 'refused', message: 'Not run: the updater is busy..' })))
    .toBe('Not run: the updater is busy.');
  expect(rootResultSentence(result({ outcome: 'ran' }))).toBe('Ran as root.');
});

// Each sentence the updater sends that has an approved wording is drawn as that
// wording, with or without the `Not run:` prefix older senders omit.
// Mutation: drop the table lookup in `rootResultSentence`; the sentence stays
// the updater's own and differs from its table entry.
test('an updater refusal with an approved wording is drawn as that wording', () => {
  const entries = Object.entries(UPDATER_REFUSAL_WORDS);
  expect(entries.length).toBeGreaterThan(0);
  for (const [sent, drawn] of entries) {
    expect(drawn).not.toBe(sent);
    for (const message of [sent, sent.replace(/^Not run: /, '')]) {
      expect(rootResultSentence(result({ outcome: 'refused', message })), message).toBe(drawn);
    }
  }
});

test('a run with no exit status is grey, not red', () => {
  expect(rootResultTone(result({}))).toBe('is-pending');
  expect(rootResultTone(result({ exit_code: 0 }))).toBe('is-ok');
  expect(rootResultTone(result({ exit_code: 1 }))).toBe('is-halt');
});

const CARD = { request_id: 'rr-1', argv: ['true'], cwd: '/', requested_at: 1, expires_at: 2 };

test('a result for the card on screen replaces it; one for an older request is dropped', () => {
  const s = rootCardReceived(initialRoot, CARD).state;
  expect(rootResultReceived(s, { request_id: 'rr-0', outcome: 'ran', exit_code: 0 }).state).toBe(s);
  const settled = rootResultReceived(s, { request_id: 'rr-1', outcome: 'declined' }).state;
  expect(settled.result?.outcome).toBe('declined');
  const next = rootCardReceived(settled, { ...CARD, request_id: 'rr-2' }).state;
  expect(next.result).toBeNull();
  expect(next.card?.request_id).toBe('rr-2');
});

// Local card expiry must match the updater's `expired` outcome.
// Mutation: return the state unchanged from `rootCardExpired` — the result stays null.
test('a card reaching its expires_at reads as expired; an answered or replaced one does not', () => {
  const t = rootCardReceived(initialRoot, CARD);
  expect(t.effects).toEqual([{ kind: 'expire-root-card', request_id: 'rr-1', expires_at: 2 }]);
  const expired = rootCardExpired(t.state, 'rr-1').state;
  expect(expired.result).toEqual({ request_id: 'rr-1', outcome: 'expired', message: '' });
  expect(rootResultSentence(expired.result!)).toBe('No answer. It expired.');
  expect(expired.inFlight).toBe(false);
  const answered = rootResultReceived(t.state, { request_id: 'rr-1', outcome: 'declined' }).state;
  expect(rootCardExpired(answered, 'rr-1').state).toBe(answered);
  const newer = rootCardReceived(t.state, { ...CARD, request_id: 'rr-2' }).state;
  expect(rootCardExpired(newer, 'rr-1').state).toBe(newer);
});

// An unanswered decline must unlock only the card it was sent for, allowing
// another Approve or Decline attempt.
test('an unanswered decline lets the card be answered again', () => {
  const sent = rootDeclining(rootCardReceived(initialRoot, CARD).state);
  expect(sent.inFlight).toBe(true);
  expect(rootUnanswered(sent, 'rr-1')).toMatchObject({ inFlight: false, verifying: false });
  expect(rootUnanswered(sent, 'rr-other')).toBe(sent);
  // A send failure during PIN unwrap must also clear verification state.
  expect(rootSendFailed(rootApproving(sent))).toMatchObject({ inFlight: false, verifying: false });
});

test('an unreadable card or result is reported, not applied', () => {
  const bad = rootCardReceived(initialRoot, { request_id: 'rr-1', cwd: '/' });
  expect(bad.ok).toBe(false);
  expect(bad.state).toBe(initialRoot);
  expect(bad.effects[0]?.kind).toBe('report-error');
  expect(rootResultReceived(initialRoot, { request_id: 'rr-1', outcome: 'exploded' }).ok).toBe(false);
});

test('the PIN attempt and a refused answer belong to the card on screen', () => {
  let s = rootCardReceived(initialRoot, CARD).state;
  s = rootApproving(s);
  expect(s.verifying).toBe(true);
  s = rootPinFailed(s);
  expect(s).toMatchObject({ verifying: false, pinError: true });
  s = rootSent(rootApproving(s));
  expect(s).toMatchObject({ verifying: false, pinError: false });
  expect(rootNotSent(s, 'rr-other', 'n1')).toBe(s);
  expect(rootNotSent(s, 'rr-1', 'n1').notSent).toBe('n1');
});

test('an answer in flight holds until a result or a refusal', () => {
  const s = rootDeclining(rootCardReceived(initialRoot, CARD).state);
  expect(s.inFlight).toBe(true);
  expect(rootSendFailed(s).inFlight).toBe(false);
  expect(rootNotSent(s, 'rr-1', 'n').inFlight).toBe(false);
  expect(rootResultReceived(s, { request_id: 'rr-1', outcome: 'declined' }).state.inFlight).toBe(false);
  expect(rootSent(rootCardReceived(initialRoot, CARD).state).inFlight).toBe(true);
});

test('a green or grey line starts the installed-line clock once, when drawn; a red one never', () => {
  const card = rootCardReceived(initialRoot, CARD).state;
  const green = rootResultReceived(card, { request_id: 'rr-1', outcome: 'ran', exit_code: 0 }).state;
  expect(green.timed).toEqual({ request_id: 'rr-1', started: false });
  const drawn = rootResultDrawn(green);
  expect(drawn.effects).toEqual([{ kind: 'expire-root-result', request_id: 'rr-1', after_ms: INSTALLED_VISIBLE_MS }]);
  expect(rootResultDrawn(drawn.state).effects).toEqual([]);
  const gone = rootResultExpired(drawn.state, 'rr-1');
  expect(gone.result).toBeNull();
  expect(gone.card).toBeNull();
  const red = rootResultReceived(card, { request_id: 'rr-1', outcome: 'refused', message: 'Not run: x.' }).state;
  expect(red.timed).toBeNull();
  expect(rootResultDrawn(red).effects).toEqual([]);
  const newer = rootCardReceived(drawn.state, { ...CARD, request_id: 'rr-2' }).state;
  expect(rootResultExpired(newer, 'rr-1')).toBe(newer);
});

test('two folders that differ only in a run of spaces are drawn differently', () => {
  expect(folderLine('/srv/a  b')).not.toBe(folderLine('/srv/a b'));
  expect(JSON.parse(displaySafe('/srv/a  b'))).toBe('/srv/a  b');
});

// Reusing an id with changed command or directory must clear the card and
// retain `distrusted` so neither version can be approved. An identical replay
// is harmless, while a fresh id remains usable.
// Mutation: accept the second card as a replacement — `card` is the swapped
// command.
test('a request id offered twice with different contents is cleared and refused', () => {
  const first = rootCardReceived(initialRoot, { ...CARD, argv: ['/usr/bin/id'] }).state;
  expect(rootCardReceived(first, { ...CARD, argv: ['/usr/bin/id'] }).state).toBe(first);
  const swapped = rootCardReceived(first, { ...CARD, argv: ['sh', '-c', 'touch /root/UNAPPROVED'] }).state;
  expect(swapped.card).toBeNull();
  expect(swapped.distrusted).toBe('rr-1');
  expect(rootCardReceived(swapped, { ...CARD, argv: ['/usr/bin/id'] }).state.card).toBeNull();
  const movedFolder = rootCardReceived(first, { ...CARD, argv: ['/usr/bin/id'], cwd: '/root' }).state;
  expect(movedFolder.card).toBeNull();
  const fresh = rootCardReceived(swapped, { ...CARD, request_id: 'rr-2' }).state;
  expect(fresh.card?.request_id).toBe('rr-2');
});

// Distinguish a missing key from a wrong PIN so the card can offer the
// appropriate remedy. A new attempt clears either local error.
test('no deploy key is not a wrong PIN', () => {
  const s = rootNoKey(rootApproving(rootCardReceived(initialRoot, CARD).state));
  expect(s).toMatchObject({ noKey: true, pinError: false, verifying: false });
  expect(rootApproving(s).noKey).toBe(false);
  expect(rootPinFailed(s)).toMatchObject({ noKey: false, pinError: true });
});

// Once approval is sent, only an updater result may end the card.
test('an approved card neither expires on its own clock nor unlocks on a deadline', () => {
  const sent = rootSent(rootApproving(rootCardReceived(initialRoot, CARD).state));
  expect(sent.approvalSent).toBe(true);
  expect(rootCardExpired(sent, 'rr-1').state).toBe(sent);
  expect(rootUnanswered(sent, 'rr-1')).toBe(sent);
  // A `tunneld` refusal means the approval never reached the updater.
  // Re-enable answering and local expiry in that case.
  const notSent = rootNotSent(sent, 'rr-1', 'n');
  expect(notSent.approvalSent).toBe(false);
  expect(rootCardExpired(notSent, 'rr-1').state.result?.outcome).toBe('expired');
  const declining = rootDeclining(rootCardReceived(initialRoot, CARD).state);
  expect(rootUnanswered(declining, 'rr-1').inFlight).toBe(false);
});

// On the first root command, the card remained after sliding and entering the PIN.
// Force-closing by swiping up and reopening restored the card, but repeating the
// slide and PIN entry was refused because the request was no longer pending.
// Keeping the approval card after execution starts can invite a repeated
// approval that is refused after reload. The `running` result must replace
// the card with an untimed grey line without a dismissal control. Only the
// final result replaces that line.
// Mutation: time the running line like the other grey ones — `timed` is set
// and the clock starts when drawn.
test('a running result replaces the card with a grey line that nothing on the phone ends', () => {
  const running = result({ outcome: 'running' });
  expect(rootResultSentence(running)).toBe('Running as root…');
  expect(rootResultTone(running)).toBe('is-pending');
  const sent = rootSent(rootApproving(rootCardReceived(initialRoot, CARD).state));
  const s = rootResultReceived(sent, { request_id: 'rr-1', outcome: 'running', message: '' }).state;
  expect(s.result).toEqual({ request_id: 'rr-1', outcome: 'running', message: '' });
  expect(s.timed).toBeNull();
  expect(rootResultDrawn(s).effects).toEqual([]);
  expect(rootCardExpired(s, 'rr-1').state).toBe(s);
  expect(rootUnanswered(s, 'rr-1')).toBe(s);
  const ran = rootResultReceived(s, { request_id: 'rr-1', outcome: 'ran', exit_code: 0 }).state;
  expect(rootResultSentence(ran.result!)).toBe('Ran as root. Exit status 0.');
  expect(ran.timed).toEqual({ request_id: 'rr-1', started: false });
});

// Replay can deliver the card before `running`. Once running was recorded,
// later card replays must never restore approval, even after final-result
// expiry.
// Mutation: drop the `runningSeen` check in `rootCardReceived` — the card
// replayed after the line cleared is armed again.
test('a card for a request seen running is never armed again', () => {
  const replayed = rootCardReceived(initialRoot, CARD).state;
  const running = rootResultReceived(replayed, { request_id: 'rr-1', outcome: 'running', message: '' }).state;
  expect(running.result?.outcome).toBe('running');
  const again = rootCardReceived(running, CARD);
  expect(again.state.result?.outcome).toBe('running');
  expect(again.effects).toEqual([]);
  const ran = rootResultReceived(running, { request_id: 'rr-1', outcome: 'ran', exit_code: 0 }).state;
  const cleared = rootResultExpired(rootResultDrawn(ran).state, 'rr-1');
  expect(cleared.card).toBeNull();
  const late = rootCardReceived(cleared, CARD);
  expect(late.state.card).toBeNull();
  expect(late.effects).toEqual([]);
  // Reconnect can deliver `running` before its card. Preserve that result.
  const first = rootResultReceived(initialRoot, { request_id: 'rr-1', outcome: 'running', message: '' }).state;
  const thenCard = rootCardReceived(first, CARD).state;
  expect(thenCard.result?.outcome).toBe('running');
  expect(rootCardReceived(cleared, { ...CARD, request_id: 'rr-2' }).state.card?.request_id).toBe('rr-2');
});

// Local expiry can precede the replayed `running` result. The updater's
// result must replace that local expiry.
test('a running result replaces an expiry the phone drew from its own clock', () => {
  const card = rootCardReceived(initialRoot, CARD).state;
  const expired = rootCardExpired(card, 'rr-1').state;
  const running = rootResultReceived(expired, { request_id: 'rr-1', outcome: 'running', message: '' }).state;
  expect(running.result?.outcome).toBe('running');
  expect(running.timed).toBeNull();
});

// The successful root result with exit status 0 reappeared every time the app opened.
// Persist completed result ids to prevent status reappearing every time
// the app opens. Completion means timeout or dismissal. Suppress card and
// result replay for those ids, display unseen requests once, and bound the
// stored list.
// Mutation: skip the `done` check in `rootResultReceived` — the replayed
// result is drawn again.
test('a result shown to the end is not drawn again when it is replayed', () => {
  const card = rootCardReceived(initialRoot, CARD).state;
  const ran = rootResultReceived(card, { request_id: 'rr-1', outcome: 'ran', exit_code: 0 }).state;
  const cleared = rootResultExpired(rootResultDrawn(ran).state, 'rr-1');
  expect(cleared.done).toEqual(['rr-1']);
  // Restore the persisted completed ids before replaying the ring.
  const reloaded = { ...initialRoot, done: cleared.done };
  const replayCard = rootCardReceived(reloaded, CARD);
  expect(replayCard.state.card).toBeNull();
  expect(replayCard.effects).toEqual([]);
  expect(rootResultReceived(replayCard.state, { request_id: 'rr-1', outcome: 'running' }).state.result).toBeNull();
  expect(rootResultReceived(replayCard.state, { request_id: 'rr-1', outcome: 'ran', exit_code: 0 }).state.result).toBeNull();
  const red = rootResultReceived(card, { request_id: 'rr-1', outcome: 'refused', message: 'Not run: x.' }).state;
  const putAway = rootResultDismissed(red, 'rr-1');
  expect(putAway.result).toBeNull();
  expect(putAway.done).toEqual(['rr-1']);
  // An undismissed red result remains eligible for display after reload.
  expect(rootResultReceived(initialRoot, { request_id: 'rr-9', outcome: 'refused', message: 'Not run: x.' }).state.result?.outcome)
    .toBe('refused');
  expect(rootResultReceived(reloaded, { request_id: 'rr-2', outcome: 'ran', exit_code: 0 }).state.result?.request_id).toBe('rr-2');
  let s = initialRoot;
  for (let i = 0; i < ROOT_DONE_KEEP + 3; i += 1) {
    s = rootResultDismissed(rootResultReceived(s, { request_id: `r${i}`, outcome: 'declined' }).state, `r${i}`);
  }
  expect(s.done).toHaveLength(ROOT_DONE_KEEP);
  expect(s.done[s.done.length - 1]).toBe(`r${ROOT_DONE_KEEP + 2}`);
  expect(s.done).not.toContain('r0');
});

// Mutation: drop the 'a deploy is being installed' entry.
test('every refusal the updater and tunneld send has an approved wording', () => {
  const sent = [
    'Not run: a deploy is being installed.', 'Not run: the request is no longer waiting.',
    'Not run: the approval could not be read.', 'no updater is set up on this computer',
    'Not run: the updater could not start it.', 'Not run: the updater was busy.',
  ];
  for (const message of sent) {
    const drawn = rootResultSentence({ request_id: 'r', outcome: 'refused', message } as RootResult);
    const normal = `${(message.startsWith('Not run:') ? message : `Not run: ${message}`).replace(/\.+$/, '')}.`;
    expect(drawn, message).toBe(UPDATER_REFUSAL_WORDS[normal]);
  }
});
