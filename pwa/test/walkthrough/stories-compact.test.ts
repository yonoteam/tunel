// @vitest-environment jsdom
//
// Exercise context polling through shim, adapter, registry, heartbeat and
// header rendering, plus signed compaction through to the harness and sheet.
// Separate component tests can pass while one of those connections is broken.
// The gauge occupies a `display:contents` slot, so a rendered but unusable
// control requires a story through the app's real entry point.
//
// Context and compaction fixture responses are opt-in via environment variables
// documented in `fixtures/fake-harness.sh`. Set them before `story()` captures
// `process.env` in `residentEnv` and clear them in `finally`. A vitest worker
// can serve multiple files. If another stack reads these variables during
// that interval, context only changes an activity-map field without trace
// output, and the compact failure override affects only `/compact` requests.
//
// Keep files separate so vitest can run them concurrently.
import { test, expect } from 'vitest';
import { startStack, binariesBuilt } from './server.js';
import { story } from './story.js';
import { Phone } from './phone.js';
import { walkthroughCanRun } from './prerequisites.js';
import { COMPACTED_TITLE, NOT_COMPACTED_TITLE, compactedPreview } from '../../src/model/trace-words.js';
import { compactStatusText } from '../../src/views/compact-sheet.js';
import { COMPACT_SHEET_SENTENCE } from '../../src/model/server-words.js';

const walkthroughRequired = process.env.TUNEL_REQUIRE_WALKTHROUGH === '1';
const runIf = test.runIf(walkthroughCanRun(binariesBuilt, walkthroughRequired));

// The ordinary echo path in `fixtures/fake-harness.sh` emits `result` so the
// shim clears its running turn state before compaction. Without that record,
// `TurnState::is_running()` remains true and `deliver_compact` returns `busy`
// without invoking the harness, preventing `compact-success` and
// `compact-refused` from reaching their expected outcomes.
// The queued `Sink::outbound` busy response must drain without another
// stdout record:
// a probe received it only after unrelated chat advanced the stdout loop.
//
// The Rust integration fixture `fake-claude.sh` still emits an ordinary
// `result` only after its two-second read timeout, just before exit. A real
// resident probe with that fixture received heartbeats until exit released
// the queued busy response. Its short lifetime could also race context
// polling, so lack of `context_pct` there did not establish a context defect.
//
// Context polling must match the subtype independently of JSON key order.
// An ordered glob requiring `type` before `subtype` failed because the shim
// serializes alphabetically. The gauge story checks the poll response.

async function openSession(phone: Phone, modelId: string): Promise<void> {
  await phone.until('the session is listed', () => phone.$(`[data-model="${modelId}"]`), 10000);
  phone.openResident(modelId);
  await phone.until('the session screen is open', () => phone.$('[data-chat]'));
}


// Check the reported value through the entire polling and rendering path.
// Presence alone also passes for an unknown-value gauge displaying a dash.
runIf('a session reports its context and the gauge shows the number it reported', async () => {
  process.env.FAKE_CLAUDE_CONTEXT_POLLS = '1';
  process.env.FAKE_CLAUDE_CONTEXT_PCT = '62';
  process.env.FAKE_CLAUDE_CONTEXT_USED = '124000';
  process.env.FAKE_CLAUDE_CONTEXT_WINDOW = '200000';
  process.env.FAKE_CLAUDE_CONTEXT_THRESHOLD = '194000';
  try {
    await story('context-gauge', async (stack) => {
      const modelId = await stack.startResident('alpha');
      const phone = new Phone(stack);
      await phone.open();
      await openSession(phone, modelId);

      // The first poll follows `init`, without chat. A later heartbeat
      // (200 ms in this stack) publishes the context reading to the header.
      await phone.until(
        'the gauge shows the percentage the fake harness reported',
        () => phone.$(`[data-context-gauge="${modelId}"]`)?.getAttribute('data-context-pct') === '62',
        15000,
      );
      const gauge = phone.$(`[data-context-gauge="${modelId}"]`)!;
      expect(gauge.getAttribute('data-context-pct')).toBe('62');
      expect(gauge.textContent).toContain('62');
      // Exclude the unknown branch, which renders a dash instead of the reading.
      expect(gauge.getAttribute('data-context-unknown')).toBeNull();
      expect(gauge.getAttribute('aria-label')).toContain('62%');
    });
  } finally {
    delete process.env.FAKE_CLAUDE_CONTEXT_POLLS;
    delete process.env.FAKE_CLAUDE_CONTEXT_PCT;
    delete process.env.FAKE_CLAUDE_CONTEXT_USED;
    delete process.env.FAKE_CLAUDE_CONTEXT_WINDOW;
    delete process.env.FAKE_CLAUDE_CONTEXT_THRESHOLD;
  }
}, 60000);


// The gauge remains tappable without a context reading. This story tests
// Compact independently of whether the gauge initially shows a number or dash.
runIf('tapping the gauge opens the sheet, and Compact reaches the harness and comes back acknowledged', async () => {
  await story('compact-success', async (stack) => {
    const modelId = await stack.startResident('beta');
    const phone = new Phone(stack);
    await phone.open();
    await openSession(phone, modelId);

    expect(phone.$('[data-compact-sheet]')).toBeNull();
    phone.tap(`[data-context-gauge="${modelId}"]`);
    await phone.until('the sheet opens', () => phone.$(`[data-compact-sheet="${modelId}"]`), 5000);

    phone.tap('[data-compact-yes]');
    const asked = phone.$('[data-compact-yes]') as HTMLButtonElement;
    expect(asked.textContent).toBe(COMPACT_SHEET_SENTENCE.compacting);
    expect(asked.disabled).toBe(true);
    expect(phone.$('[data-compact-status]')).toBeNull();
    // Exercise signed `compact` through tunnel admission, `CpToShim::Compact`,
    // `/compact` on harness stdin, and the measured success response sequence.
    await phone.until(
      'the server acknowledges the compaction',
      () => phone.$('[data-compact-result="compacted"]'),
      20000,
    );
    expect(phone.$('[data-compact-status]')?.getAttribute('data-compact-status')).toBe('acknowledged');
    expect(phone.$('[data-compact-status] .s-main')?.textContent)
      .toBe(compactStatusText({ state: 'acknowledged', result: 'compacted' }));
    expect((phone.$('[data-compact-yes]') as HTMLButtonElement).textContent).toBe('Compact');
    expect((phone.$('[data-compact-yes]') as HTMLButtonElement).disabled).toBe(false);
    // Keep the outcome sheet open until the operator dismisses it with
    // Cancel or a backdrop tap.
    expect(phone.$(`[data-compact-sheet="${modelId}"]`)).not.toBeNull();
    // The harness's compaction records draw one bubble in the conversation,
    // from its boundary, and nothing else.
    await phone.until('the compaction bubble is drawn', () => phone.$('[data-compaction="compacted"]'), 20000);
    expect(phone.all('[data-compaction]')).toHaveLength(1);
    const bubble = phone.$('[data-compaction="compacted"]')!;
    expect(bubble.querySelector('[data-record-title]')?.textContent).toBe(COMPACTED_TITLE);
    expect(bubble.querySelector('[data-record-preview]')?.textContent).toBe(compactedPreview(41391, 3716));
    expect(phone.$('.trace-tail [data-raw]')).toBeNull();
    expect(phone.$('.trace-tail [data-result]')).toBeNull();
  });
}, 60000);


// Require the harness detail rather than the generic no-detail fallback
// from `compact-sheet.ts`. Checking any sentence would miss dropped detail.
runIf('a compaction the harness refuses shows the harness\'s own sentence', async () => {
  process.env.FAKE_CLAUDE_COMPACT_RESULT = 'failed';
  try {
    await story('compact-refused', async (stack) => {
      const modelId = await stack.startResident('gamma');
      const phone = new Phone(stack);
      await phone.open();
      await openSession(phone, modelId);

      phone.tap(`[data-context-gauge="${modelId}"]`);
      await phone.until('the sheet opens', () => phone.$(`[data-compact-sheet="${modelId}"]`), 5000);
      phone.tap('[data-compact-yes]');

      await phone.until(
        'the server reports the compaction failed',
        () => phone.$('[data-compact-result="failed"]'),
        20000,
      );
      // Require the measured `FAKE_CLAUDE_COMPACT_ERROR` detail after transport
      // through shim, daemon and wire.
      expect(phone.screen()).toContain('Not enough messages to compact.');
      expect(phone.screen()).not.toContain('Compacting failed, and the server did not say why.');
      await phone.until('the failed compaction bubble is drawn', () => phone.$('[data-compaction="failed"]'), 20000);
      expect(phone.all('[data-compaction]')).toHaveLength(1);
      expect(phone.$('[data-compaction="failed"] [data-record-title]')?.textContent).toBe(NOT_COMPACTED_TITLE);
    });
  } finally {
    delete process.env.FAKE_CLAUDE_COMPACT_RESULT;
  }
}, 60000);


// Leave context polls disabled but establish a completed chat. This selects
// `not-reported`, distinguishing a stale shim from a session that has not spoken.
runIf('a session that has reported nothing draws a dash, and the sheet gives the stale-shim explanation', async () => {
  await story('context-unreported', async (stack) => {
    const modelId = await stack.startResident('delta');
    const phone = new Phone(stack);
    await phone.open();
    await openSession(phone, modelId);

    await phone.untilTakesMessages(modelId);
    // Establish harness output before testing the missing context reading.
    // Otherwise startup delay could explain the dash.
    phone.typeInto('[data-chat]', 'are you there');
    phone.slide('[data-send]');
    await phone.until('the resident answers', () => phone.screen().includes('echo: are you there'), 15000);

    const gauge = phone.$(`[data-context-gauge="${modelId}"]`)!;
    expect(gauge.getAttribute('data-context-pct')).toBe('none');
    expect(gauge.getAttribute('data-context-unknown')).toBe('not-reported');
    expect(gauge.textContent).toContain('–');

    phone.tap(`[data-context-gauge="${modelId}"]`);
    await phone.until('the sheet opens', () => phone.$(`[data-compact-sheet="${modelId}"]`), 5000);
    expect(phone.$('[data-context-unknown-why]')?.getAttribute('data-context-unknown-why')).toBe('not-reported');
    expect(phone.$('[data-context-unknown-why]')?.textContent).toMatch(/Restart the resident/);
  });
}, 60000);
