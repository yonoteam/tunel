// @vitest-environment jsdom
//
// The root card, driven end to end: a real `tunneld`, a real `tunel-cp`, real
// residents, and the fake updater (`fixtures/fake-updater.mjs`) standing in
// for `tunel-updated`. The fixture rebuilds `rootInnerString` from its own
// copy of the card and verifies the phone's signature with Node's own ed25519,
// so "the signature verified" below is a third implementation agreeing.
//
// The operator asked for this in these words: "enabling me to accept sudo
// commands by typing the registered pin".
import { test, expect } from 'vitest';
import { binariesBuilt, until, type Stack } from './server.js';
import { story } from './story.js';
import { Phone } from './phone.js';
import { walkthroughCanRun } from './prerequisites.js';
import { testWindow } from '../helpers/test-window.js';

const walkthroughRequired = process.env.TUNEL_REQUIRE_WALKTHROUGH === '1';
const runIf = test.runIf(walkthroughCanRun(binariesBuilt, walkthroughRequired));

/** The deploy key, enrolled the way the operator's thumb does it. The root
 *  card is approved with this same key and PIN. */
async function enrolDeployKey(phone: Phone, pin: string): Promise<void> {
  if (phone.$('[data-open-settings]')) phone.tap('[data-open-settings]');
  phone.tap('[data-deploy-enroll-toggle]');
  phone.typeInto('[data-deploy-enroll-pin]', pin);
  phone.typeInto('[data-deploy-enroll-pin2]', pin);
  phone.tap('[data-deploy-enroll-submit]');
  await phone.until(
    'the enrolment ceremony answered with a fingerprint',
    () => phone.$('[data-deploy-enroll-fp-value]')?.textContent,
    10000,
  );
  phone.tap('[data-deploy-enroll-done]');
  phone.tap('[data-settings-back]');
}

async function untilCard(phone: Phone, requestId: string): Promise<HTMLElement> {
  await phone.until('the root card renders on the landing', () => phone.$(`[data-root-card="${requestId}"]`), 10000);
  return phone.$(`[data-root-card="${requestId}"]`)!;
}

function approveRootCard(phone: Phone, pin: string): void {
  phone.slide('[data-root-slide]');
  phone.typeInto('[data-root-pin]', pin);
  phone.tap('[data-root-submit]');
}

async function untilResult(phone: Phone, outcome: string): Promise<string> {
  await phone.until(`the root card settles as ${outcome}`, () => phone.$(`[data-root-result="${outcome}"]`), 10000);
  return phone.$(`[data-root-result="${outcome}"]`)!.textContent ?? '';
}

async function residentNamed(stack: Stack, phone: Phone, name: string): Promise<string> {
  const id = await stack.startResident(name);
  await phone.until('the resident is on the landing', () => phone.activityState(id), 10000);
  return id;
}

runIf('a root command is approved with the slide and the deploy PIN, and runs', async () => {
  await story('root-approve', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    const modelId = await residentNamed(stack, phone, 'fixer');
    await enrolDeployKey(phone, '4242');

    const argv = ['apt-get', 'install', '-y', 'ollama'];
    const cwd = '/home/op/projects/x';
    const { requestId } = await stack.stageRootCard({ argv, cwd, model_id: modelId });
    const card = await untilCard(phone, requestId);

    expect(card.querySelector('[data-root-title]')?.textContent).toBe('fixer asks to run as root');
    expect(card.querySelector('[data-root-command]')?.textContent).toBe('apt-get install -y ollama');
    expect(card.querySelector('[data-root-command]')?.tagName).toBe('CODE');
    expect(card.querySelector('[data-root-cwd]')?.textContent).toBe('in /home/op/projects/x');
    expect(card.querySelector('[data-root-consequence]')?.textContent).toBe('Runs as root on this computer.');
    expect(card.querySelector('[data-root-decline]')?.textContent).toBe('Decline');
    expect(phone.screen()).toContain('Slide to approve');

    // A wrong PIN is caught on the phone: the deploy card's line, and nothing
    // reaches the updater.
    approveRootCard(phone, '0000');
    await phone.until('the wrong PIN is reported', () => {
      const line = phone.$('[data-root-pin-error]');
      return line && !line.hidden ? line : null;
    }, 10000);
    expect(phone.$('[data-root-pin-error]')?.textContent).toBe('Wrong PIN. Try again.');
    expect(await stack.rootResponses()).toEqual([]);

    phone.typeInto('[data-root-pin]', '4242');
    phone.tap('[data-root-submit]');
    expect(await untilResult(phone, 'ran')).toContain('Ran as root. Exit status 0.');
    expect(phone.$(`[data-root-card="${requestId}"]`)).toBeNull();

    const responses = await stack.rootResponses();
    expect(responses).toHaveLength(1);
    expect(responses[0]).toMatchObject({ request_id: requestId, decision: 'approve', verified: true });
  });
}, 60000);

runIf('a root command is declined with one tap and no PIN', async () => {
  await story('root-decline', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    // No session named: the card falls back to its generic title.
    const { requestId } = await stack.stageRootCard({ argv: ['reboot'], cwd: '/' });
    const card = await untilCard(phone, requestId);
    expect(card.querySelector('[data-root-title]')?.textContent).toBe('A session asks to run as root');

    phone.tap('[data-root-decline]');
    // In flight from the tap: a second tap cannot send a second answer.
    expect((phone.$('[data-root-decline]') as HTMLButtonElement | null)?.disabled ?? true).toBe(true);
    expect(await untilResult(phone, 'declined')).toContain('Declined.');
    const responses = await stack.rootResponses();
    expect(responses).toEqual([expect.objectContaining({ request_id: requestId, decision: 'decline' })]);

    // A grey line is not something to put away: no ×, as on every card.
    expect(phone.$('[data-root-result] [data-dismiss]')).toBeNull();
  });
}, 60000);

runIf('a root card the session stopped waiting on says nothing ran', async () => {
  await story('root-withdrawn', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    const { requestId } = await stack.stageRootCard({ argv: ['true'], cwd: '/' });
    await untilCard(phone, requestId);
    await stack.withdrawRootCard(requestId);
    expect(await untilResult(phone, 'withdrawn')).toContain('The session stopped waiting. Nothing ran.');
    expect(phone.$('[data-root-slide]')).toBeNull();
    expect(await stack.rootResponses()).toEqual([]);
  });
}, 60000);

runIf('a root card and a deploy card wait together, and each approves its own record', async () => {
  await story('root-and-deploy', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    await enrolDeployKey(phone, '5151');

    const { requestId: deployId } = await stack.stageDeployCard({ claimed_summary: 'a build' });
    const { requestId: rootId } = await stack.stageRootCard({ argv: ['systemctl', 'restart', 'ollama'], cwd: '/' });
    await untilCard(phone, rootId);
    await phone.until('the deploy card renders too', () => phone.$(`[data-deploy-request="${deployId}"]`), 10000);

    // Below the deploy card when both are waiting.
    const deployNode = phone.$(`[data-deploy-request="${deployId}"]`)!;
    const rootNode = phone.$(`[data-root-card="${rootId}"]`)!;
    expect(deployNode.compareDocumentPosition(rootNode) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();

    approveRootCard(phone, '5151');
    await untilResult(phone, 'ran');
    expect(await stack.rootResponses()).toEqual([
      expect.objectContaining({ request_id: rootId, decision: 'approve', verified: true }),
    ]);
    // The deploy card is untouched and still waiting for its own approval.
    expect(phone.$('[data-deploy-approve-section]')).not.toBeNull();

    phone.slide('[data-deploy-slide]');
    phone.typeInto('[data-deploy-pin]', '5151');
    phone.tap('[data-deploy-submit]');
    await phone.until('the deploy settles as installed', () => phone.$('[data-deploy-result="installed"]'), 10000);
    // And the root answer is still the one it was: nothing more reached the
    // updater. (Its green line clears itself on the installed-line clock, so
    // whether it is still drawn depends on how long the deploy took.)
    expect(await stack.rootResponses()).toHaveLength(1);
  });
}, 60000);

runIf('a command with an invisible reversing character is drawn visibly and signed raw', async () => {
  await story('root-odd-characters', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    await enrolDeployKey(phone, '7070');

    const argv = ['sh', '-c', 'echo a\u202eb'];
    // Two spaces in the folder: drawn so it cannot pass for one.
    const { requestId } = await stack.stageRootCard({ argv, cwd: '/srv/odd  dir' });
    const card = await untilCard(phone, requestId);
    const command = card.querySelector('[data-root-command]')?.textContent ?? '';
    // The override is written out, not obeyed, and the argument with a space
    // is one quoted argument, not two.
    expect(command).toBe('sh -c "echo a\\u202eb"');
    expect(command).not.toContain('\u202e');
    expect(card.querySelector('[data-root-cwd]')?.textContent).toBe('in "/srv/odd \\u0020dir"');
    expect(card.querySelector('[data-root-cwd]')?.textContent).not.toBe('in "/srv/odd dir"');

    approveRootCard(phone, '7070');
    await untilResult(phone, 'ran');
    // Verified over the raw argv and cwd the fixture offered, not the text
    // drawn on screen.
    expect(await stack.rootResponses()).toEqual([
      expect.objectContaining({ request_id: requestId, decision: 'approve', verified: true }),
    ]);
  });
}, 60000);

runIf('a root answer tunneld refuses reads as not sent, on the card and only there', async () => {
  await story('root-not-sent', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    const { requestId } = await stack.stageRootCard({ argv: ['true'], cwd: '/' });
    await untilCard(phone, requestId);

    // A phone whose clock is an hour slow: the answer is signed with an
    // `issued_at` outside the freshness window, and `tunneld` refuses it as
    // stale before it reaches the updater. Only the clock is stood in for, and
    // only while the answer is composed; the tap, the signing, the wire and
    // the refusal are all real.
    phone.asThisDevice((conn) => {
      const send = conn.sendRootResponse.bind(conn);
      conn.sendRootResponse = (...args: Parameters<typeof send>) => {
        const realNow = Date.now;
        Date.now = () => realNow() - 60 * 60 * 1000;
        try { return send(...args); } finally { Date.now = realNow; }
      };
    });
    phone.tap('[data-root-decline]');

    await phone.until('the card says the answer was not sent', () => phone.$('[data-root-not-sent]'), 10000);
    expect(phone.$('[data-root-not-sent]')?.textContent).toBe('The root command was not sent.');
    // One message about the tap, not two: no landing refusal line beside it.
    // The card's line is drawn on the event's own render; the refusal frame
    // itself is drawn on the next coalesced one. Asserting the landing line
    // absent before that render has run would pass on the double draw, as it
    // did when this story was first mutated.
    await phone.until('the refusal record has reached the app', () =>
      phone.frames('control').some((f) => f.type === 'refused'), 10000);
    await testWindow(300, 'the coalesced render that draws a landing refusal has run');
    expect(phone.$('[data-refusals]')).toBeNull();
    expect(phone.screen()).not.toContain('Root command');
    // Nothing reached the updater, and the card can be answered again.
    expect(await stack.rootResponses()).toEqual([]);
    expect((phone.$('[data-root-decline]') as HTMLButtonElement).disabled).toBe(false);
    // A red line, so it carries the ×.
    phone.tap('[data-root-not-sent] [data-dismiss]');
    expect(phone.$('[data-root-not-sent]')).toBeNull();
  });
}, 60000);

runIf('a card whose command changes under the same request is cleared, and nothing is signed', async () => {
  await story('root-swapped', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    await enrolDeployKey(phone, '8080');

    // The card the operator reads, armed and with the PIN typed.
    const { requestId } = await stack.stageRootCard({ argv: ['/usr/bin/id'], cwd: '/' });
    await untilCard(phone, requestId);
    phone.slide('[data-root-slide]');
    phone.typeInto('[data-root-pin]', '8080');

    // The same request offered again with another command, as a compromised
    // relay would. The updater never does this.
    await stack.stageRootCard({ request_id: requestId, argv: ['sh', '-c', 'touch /root/UNAPPROVED'], cwd: '/' });
    await phone.until('the card is taken off the screen', () => !phone.$('[data-root-card]'), 10000);
    expect(phone.$('[data-root-submit]')).toBeNull();
    expect(phone.screen()).not.toContain('UNAPPROVED');
    expect(phone.screen()).not.toContain('/usr/bin/id');
    expect(await stack.rootResponses()).toEqual([]);

    // A fresh request is drawn and can be answered as usual.
    const { requestId: fresh } = await stack.stageRootCard({ argv: ['true'], cwd: '/' });
    await untilCard(phone, fresh);
    phone.tap('[data-root-decline]');
    await untilResult(phone, 'declined');
    expect(await stack.rootResponses()).toEqual([
      expect.objectContaining({ request_id: fresh, decision: 'decline' }),
    ]);
  });
}, 60000);

// The operator, on device on 11 November: "After that, the sudo card does not
// disappear immediately like the deploy cards." Once the PIN is in, the deploy
// card gives its slide and PIN up for a grey line at once, before the updater
// has said anything; the root card kept them, locked and silent, until the
// updater's answer came. Staged `quiet`, the updater holds its answer here, so
// what the phone draws in that gap is what is asserted.
runIf('a root card changes as soon as the PIN is in, before the updater answers', async () => {
  await story('root-sent-at-once', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    await enrolDeployKey(phone, '7070');
    const { requestId } = await stack.stageRootCard({ argv: ['/usr/bin/id'], cwd: '/', quiet: true });
    await untilCard(phone, requestId);

    approveRootCard(phone, '7070');
    await phone.until('the card shows its approval is out', () => phone.$('[data-root-checking]'), 10000);
    // The updater has the approval and has not answered it.
    await until('the updater holds the verified approval', async () => (await stack.rootResponses()).length > 0);
    expect(await stack.rootResponses()).toEqual([
      expect.objectContaining({ request_id: requestId, decision: 'approve', verified: true }),
    ]);
    expect(phone.$('[data-root-result]')).toBeNull();
    expect(phone.$('[data-root-checking]')).not.toBeNull();
    const line = phone.$('[data-root-checking]')!;
    expect(line.textContent).toBe('Checking the PIN…');
    // The deploy card's shape for the same moment: grey, no ×, no control.
    expect(line.classList.contains('is-pending')).toBe(true);
    expect(phone.$(`[data-root-card="${requestId}"] [data-dismiss]`)).toBeNull();
    expect(phone.$('[data-root-slide]')).toBeNull();
    expect(phone.$('[data-root-pin]')).toBeNull();
    expect(phone.$('[data-root-submit]')).toBeNull();
    expect(phone.$('[data-root-decline]')).toBeNull();
    // The command and folder stay on screen above it.
    expect(phone.$('[data-root-command]')?.textContent).toBe('/usr/bin/id');

    await stack.startRootCommand(requestId);
    expect(await untilResult(phone, 'running')).toBe('Running as root…');
    expect(phone.$('[data-root-checking]')).toBeNull();
    await stack.finishRootCommand(requestId, 0);
    expect(await untilResult(phone, 'ran')).toBe('Ran as root. Exit status 0.');
  });
}, 60000);

// The operator, on the first root command approved from the phone: "The card
// appeared, I slided and entered the pin, but the card was not going away. I
// force-closed (swiped up) tunel and opened it again. The card was there, I
// slided and entered the pin again. It said that the card was no longer
// there." The command had been running for minutes, and nothing said so; after
// the reload the ring replayed the card and the phone armed it again.
runIf('an approved root command says it is running, across a reload, until it ends', async () => {
  await story('root-running', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    await enrolDeployKey(phone, '6060');
    const { requestId } = await stack.stageRootCard({ argv: ['sh', '-c', 'apt-get upgrade -y'], cwd: '/', hold: true });
    await untilCard(phone, requestId);

    approveRootCard(phone, '6060');
    expect(await untilResult(phone, 'running')).toBe('Running as root…');
    expect(phone.$('[data-root-slide]')).toBeNull();
    expect(phone.$('[data-root-decline]')).toBeNull();
    expect(phone.$('[data-root-pin]')).toBeNull();
    // A grey line, and not something to put away: no ×.
    expect(phone.$('[data-root-result="running"]')?.classList.contains('is-pending')).toBe(true);
    expect(phone.$('[data-root-result] [data-dismiss]')).toBeNull();

    // The operator closes the app and opens it again while it runs. The ring
    // replays the card and then the running result.
    phone.dispose();
    const reloaded = new Phone(stack);
    reloaded.storage = phone.storage;
    await reloaded.open();
    await reloaded.until(
      'the reloaded device has been sent the running result',
      () => reloaded.received('update', 'root_result', requestId) > 0,
      10000,
    );
    expect(await untilResult(reloaded, 'running')).toBe('Running as root…');
    expect(reloaded.$('[data-root-slide]')).toBeNull();
    expect(reloaded.$(`[data-root-card="${requestId}"]`)).toBeNull();
    // It stays that way: no clock of the phone's own ends it or re-arms it.
    await testWindow(300, 'nothing on the phone changes a running line by itself');
    expect(reloaded.$('[data-root-result="running"]')).not.toBeNull();
    expect(reloaded.$('[data-root-slide]')).toBeNull();

    await stack.finishRootCommand(requestId, 0);
    expect(await untilResult(reloaded, 'ran')).toContain('Ran as root. Exit status 0.');
    expect(reloaded.$('[data-root-result="running"]')).toBeNull();
    expect(await stack.rootResponses()).toEqual([
      expect.objectContaining({ request_id: requestId, decision: 'approve', verified: true }),
    ]);
  });
}, 60000);

// The operator: "the 'Ran as root. Exit status 0' reappears every time the
// tunel app is open." Every connection is sent the last root card and result
// again, and the phone drew the result as new each time.
runIf('a root result shown to the end does not come back when the app is opened again', async () => {
  await story('root-result-not-replayed', async (stack) => {
    const phone = new Phone(stack);
    phone.installedVisibleMs = 300;
    await phone.open();
    await enrolDeployKey(phone, '7070');
    const { requestId } = await stack.stageRootCard({ argv: ['true'], cwd: '/' });
    await untilCard(phone, requestId);
    approveRootCard(phone, '7070');
    expect(await untilResult(phone, 'ran')).toContain('Ran as root. Exit status 0.');
    await phone.until('the green line has put itself away', () => phone.$('[data-root-result]') === null, 10000);

    // The operator opens the app again: same device, same storage.
    phone.dispose();
    const reloaded = new Phone(stack);
    reloaded.storage = phone.storage;
    // The app's own clock here, so a line drawn again would still be on
    // screen when the window below ends.
    await reloaded.open();
    await reloaded.until(
      'the reloaded device has been sent the result again',
      () => reloaded.received('update', 'root_result', requestId) > 0,
      10000,
    );
    await testWindow(300, 'a replayed result would be drawn on its own render');
    expect(reloaded.$('[data-root-result]')).toBeNull();
    expect(reloaded.$(`[data-root-card="${requestId}"]`)).toBeNull();
    expect(reloaded.screen()).not.toContain('Ran as root');
  });
}, 60000);
