# Device stories — real WebKit, real iPhone metrics, real stack

## What this is, and why it exists beside the jsdom walkthrough

`pwa/test/walkthrough/` drives the app against a real `tunneld`, a real
`tunel-cp` and real residents, but the browser side is jsdom. jsdom is fast
and runs in `npm test`, and it is enough to prove a control is wired — but it
reports zero for every geometric measurement and implements neither
`PointerEvent` nor `setPointerCapture`. It cannot tell you whether a control
is actually on screen, sized to a finger, or reachable by a real gesture.

Every defect the operator has found on the device fell through exactly that
hole: a banner shoving the listing off screen, a composer font under 16px
zooming the phone, a tool-call disclosure rendering as a blank hairline
strip, a redraw silently destroying what was being typed. All of it passed
the whole jsdom suite.

This layer (`pwa/test/device/`) reuses the walkthrough's own stack —
`startStack` from `pwa/test/walkthrough/server.ts`, so it is the same real
`tunneld`/`tunel-cp`/resident triple, not a second implementation — but drives
it with a real Playwright WebKit page at real `iPhone 11` metrics
(`IPHONE` in `screen.ts`), tapping and sliding the way a finger does. It is
not a replacement for the walkthrough: it is slower (a real browser process
per story) and narrower in what it asserts, and exists only to measure what
jsdom structurally cannot.

## Prerequisites

```bash
cargo build --workspace
npm --prefix pwa run build
npx playwright install webkit
```

`deviceReady()` in `screen.ts` checks for the debug binaries, the built app
bundle (`pwa/dist/app.js`), and WebKit under the Playwright cache
(`webkit.executablePath()`). Missing any one of the three is a skip, not a
failure — unless the gate is told otherwise (below).

## Running the gate

```bash
npm --prefix pwa run test:device
```

That sets `TUNEL_RUN_DEVICE=1`, which lifts a static exclusion in
`vitest.config.ts` — without it, a bare `vitest run test/device` collects
nothing and exits 1 (the exclusion exists so a clean checkout, where the
default `npm test` runs before the PWA build, does not 404 trying to serve a
bundle that does not exist yet).

By default a missing prerequisite is a silent skip. Set
`TUNEL_REQUIRE_DEVICE=1` to make that an error instead — the same rule the
walkthrough and `check:targets` learned the hard way: a gate that can
quietly not run is worse than one that fails loudly.

### Build first. This gate reads `pwa/dist`, not `pwa/src`

**`test:device` does not build, and the stack serves the built bundle**
(`pwa_dir` is `<repo>/pwa/dist` unless `TUNEL_DEVICE_DIST` names another,
set once as `DEVICE_DIST` in `test/walkthrough/server.ts`). So a run started after editing `pwa/src` and
before `npm run build` measures **the previous build** — the source change is
simply not present in what the browser loads.

```bash
npm --prefix pwa run build && npm --prefix pwa run test:device
```

This is not theoretical. On 17 August it produced a false green in the worst
possible place: a task deliberately broke the pointer-capture helper to check
that the story guarding it would fail, and the story **passed**, because the
mutation was in `src` and the browser was running the last build. The
extraction would have been recorded as verified when nothing had verified it.
Rebuild immediately before any device run whose result you intend to believe,
including — especially — a mutation run that is supposed to fail.

**`TUNEL_DEVICE_DIST` chooses another build.** Set it to a `dist` directory
(an absolute path; a relative one resolves from the current directory) and
every stack serves that directory as `pwa_dir`, and `deviceReady()` checks
for its `app.js` instead of `pwa/dist/app.js`. Both read `DEVICE_DIST` in
`test/walkthrough/server.ts`, resolved once. Unset, it is this checkout's
`pwa/dist`. A replay uses it to serve the build a recording was made on;
`Screen.buildId()` returns the `tunel-shell-…` id in the `sw.js` actually
served, so a run can say which build it measured.

`make check-everything` is safe here: `pwa-build` runs before `pwa-device`. It is the
hand-run gate, in the middle of editing, that lies.

```bash
TUNEL_REQUIRE_DEVICE=1 npm --prefix pwa run test:device
```

Playwright tracing is on for every story (`Screen.open()` starts it,
`Screen.close()` writes `trace.zip`) — nothing further is needed to get one.

## Copying and running a scratch scenario

`scenario-template.ts` in this directory is the instrument: the same
`deviceStory`/`Screen`/`IPHONE` the gated stories use, with a body meant to
be edited. A scenario that proves something worth keeping is promoted by
moving its body into `stories.test.ts` and adding assertions — there is no
rewrite, and there is exactly one way to stand a stack up.

```bash
cp pwa/test/device/scenario-template.ts tmp/scratch/sim/mine.test.ts
# edit tmp/scratch/sim/mine.test.ts between the "edit below/above this line" markers
cd pwa && npx vitest run --dir ../tmp/scratch/sim mine --reporter=verbose
```

Two things about that command are not how you would guess it works, and the
template's own header comment says the same:

- **`tsx` is not installed in this project, and must not be added** to run a
  scenario. `vitest` already has the TypeScript/ESM setup a scenario needs,
  so it runs *through* vitest rather than a standalone script runner —
  which is also why the template is a `test()`, not bare top-level code: a
  file vitest collects with zero registered tests fails afterwards as "No
  test suite found in file", even though the body above that point already
  ran to completion.
- **The copy's filename needs `.test.` in it.** Vitest's default `include`
  only picks up `*.test.*`/`*.spec.*` files; `--dir` only changes which
  directory is scanned, not that pattern. `tmp/scratch/sim/mine.ts` collects
  nothing; `tmp/scratch/sim/mine.test.ts` does.
- **`--reporter=verbose` is not optional.** Vitest's default reporter
  swallows a passing test's `console.log` output, and the printed hand-poke
  command and screenshot path are the entire point of running this.

`tmp/scratch/sim/node_modules` must be a symlink to `pwa/node_modules`, so imports resolve from a scratch scenario the same way they do inside
`pwa/`. From the checkout's root:

    mkdir -p tmp/scratch/sim && ln -s ../../../pwa/node_modules tmp/scratch/sim/node_modules

The template also carries an `afterEach(teardownLiveDeviceStory)` — copy it
along with everything else. `stories.test.ts` needs the same hook for the
same reason: a vitest timeout rejects the test's own promise while
`deviceStory`'s `try`/`finally` is still parked mid-`await`, so that
`finally` never runs, and this hook is the net that still tears the stack
down. Proven, not assumed: a scenario built without the hook, deliberately
made to exceed a short timeout, left `tunneld`/`tunel-cp`/the resident all
running afterward; the identical scenario with the hook left nothing.

### Watching it happen

By default every story runs headless. Set `SIM_HEADED=1` to launch a real,
visible WebKit window instead:

```bash
cd pwa && SIM_HEADED=1 npx vitest run --dir ../tmp/scratch/sim mine --reporter=verbose
```

This is opt-in for a reason: it opens a window **on the operator's own
desktop**. Do not set it in a script or CI path, and warn a human before
running it on their machine — the same courtesy owed before running anything
else that pops a dialog or a window unannounced.

## Where output lands

- **Screenshots and traces** land in `tmp/device/<name passed to
  deviceStory>/` (`TUNEL_DEVICE_OUTPUT_ROOT` replaces `tmp/device`) —
  `<name>.png` and `trace.zip` — regardless of where the
  script that produced them lives. The template's own `deviceStory('scratch',
  ...)` call writes to `tmp/device/scratch/`, whether the script
  itself sits at `pwa/test/device/scenario-template.ts` or a copy at
  `tmp/scratch/sim/mine.test.ts`. Renaming the copy does not rename the output
  directory — the string passed to `deviceStory` does.
- **The scratch scripts themselves** live wherever you copy them, by
  convention `tmp/scratch/sim/<name>.test.ts`.
- **The stack itself** — `tunneld`'s and `tunel-cp`'s config, logs, the
  registry, and each resident's working directory — lives in
  `tmp/t/device-<run>/<name passed to deviceStory>/` under the main checkout,
  even when the run starts in a worktree (`scratchRootForRun` and
  `startStack` in `pwa/test/walkthrough/server.ts`;
  with `TUNEL_WALKTHROUGH_SCRATCH_ROOT=<dir>` set, stacks go to the sibling
  `d<basename of dir>` instead). That is also where a leaked process's
  command line points, which is what makes `pgrep -fla
  "tmp/t/device-"` the right way to check for stragglers
  (see "How long a hold lasts" below) — a third directory from the two
  above, not a typo of either.
- **Gated stories'** output lands the same way, under
  `tmp/device/<story-name>/` — see the `deviceStory(...)` call at the
  top of each story in `stories.test.ts`.

## Inspecting a trace

```bash
npx playwright show-trace tmp/device/<story>/trace.zip
```

Opens the Playwright trace viewer — a full timeline of DOM snapshots,
network activity, and console output for the run, scrubbed after the fact.
This is how the operator reviews a run nobody watched live; watching headed
mode in real time is the cost this whole layer exists to remove.

## Recording a hand-found defect as code

Found something by poking at a live stack (see below) that is not yet
covered? Record the actions as a starting point for a real story:

```bash
npx playwright codegen -b wk --device="iPhone 11"
```

`--device` should match the `IPHONE` constant in `screen.ts` — written out
here because `codegen` is a separate Playwright invocation, not sourced from
that module, so nothing enforces the two staying in sync but a human noticing
if they drift. The generated code is a starting point, not something to trust
uncritically: `tap()` and `slide()` in `screen.ts` carry the trade-offs
codegen's own recorded actions do not know about (occlusion checking,
stepped pointer moves for a slide gesture) — read their doc comments before
copying codegen's output verbatim into a story.

## Taking a live stack over by hand

Every scratch scenario prints a ready-to-paste command — a fresh, single-use
pairing token, because a pairing token is redeemed once and a reused URL
fails as unknown rather than enrolling a second device:

```
npx playwright wk --device="iPhone 11" --ignore-https-errors "https://127.0.0.1:<port>/#pair=<bundle>"
```

Pasting that into a terminal opens a real, visible WebKit window against the
same live stack the scenario just stood up, paired and looking at the
session list. Run the scenario with `SIM_HOLD=1` first so the stack stays up
long enough to paste the command into a second terminal:

```bash
cd pwa && SIM_HOLD=1 npx vitest run --dir ../tmp/scratch/sim mine --reporter=verbose
```

### How long a hold lasts, and how it ends

A held scenario has **no time limit** — `SIM_HOLD=1` passes `0` as the
test's own timeout, which disables vitest's per-test timeout outright rather
than merely lengthening it (confirmed against `@vitest/runner`'s
`withTimeout`, and confirmed by actually holding a stack open past three
minutes and pairing against it again from a second, independent connection).
It stays up until you end it.

**Ctrl-C in the terminal running it tears the whole stack down** —
`tunneld`, `tunel-cp`, and the resident, not just the `vitest` process. That
took a deliberate fix to be true: `tunel-cp` and any resident it starts run
in their own detached process group specifically so a normal run can kill
them as a group, and a *detached* group is exactly what a terminal's Ctrl-C
does not reach on its own — only `tunneld` is in the foreground group Ctrl-C
signals. Vitest's own SIGINT handling doesn't help either; it calls
`process.exit()` without running any cleanup. The handler lives in
`deviceStory` itself (`screen.ts`), not in the template or in any individual
scenario: it is registered the moment a stack comes up and calls the stack's
synchronous `stop()` — the same group-kill the normal teardown uses — before
the process exits, so Ctrl-C reaches all three regardless of which scenario
file is running. This was verified by sending a real `SIGINT` to a held
stack's processes and confirming `tunneld`/`tunel-cp`/the resident were all
gone afterward, not by reasoning about it.

**This still holds with more than one scratch file under `tmp/scratch/sim/`.**
Vitest's default pool reuses one worker process across multiple test files in
a run, so `vitest run --dir ../tmp/scratch/sim` with several scratch files
present can load more than one into the same worker — each `deviceStory` call
registering its own `SIGINT` handler on the same `process` object. Node calls
listeners in registration order, and the first one to register is not
necessarily the one holding the stack that's actually still live.
`teardownLiveDeviceStory` (`screen.ts`) removes the listener the moment a
story stops needing it — normal completion, a thrown error, or a vitest
timeout calling it from `afterEach` — rather than leaving it registered for
the rest of the worker's life, so a story that is still holding never has its
listener removed early. Verified directly, not reasoned about: two scenarios
sharing one worker, the first finished and the second holding; a real
`SIGINT` to the whole process group correctly tore down the second (live)
one's stack. Before this fix, the same setup left the live scenario's
`tunneld`/`tunel-cp`/resident all running, because the finished scenario's
stale handler answered the signal first.

**If you interrupt a scenario any other way** — killing the terminal window
itself, `kill -9` on the wrong process, a crash — that handler never runs
and the stack can leak. Check for stragglers among the test stacks,
never anything under `/etc/tunel/` or `/usr/local/bin/`:

```bash
pgrep -fla "tmp/t/device-"   # the name passed to deviceStory, see "Where output lands" above
```

and kill anything it finds.

## Checking the live deployment, read-only

Everything above boots a throwaway stack. There is one thing you can ask the
**deployed** server directly, without root and without a phone: what it is
actually serving.

The server end of the tunnel is on this machine — `wg0` holds `10.7.0.1/24` —
so `https://10.7.0.1:8443` is a local address, not something reached over a
VPN client. `-k` is needed because the certificate is the install's own.

```bash
# what the live server serves, versus what this checkout builds
curl -sk https://10.7.0.1:8443/sw.js | grep -o 'tunel-shell-[a-f0-9]*' | head -1
grep -o 'tunel-shell-[a-f0-9]*' pwa/dist/sw.js | head -1

# the security headers a phone actually receives
curl -sk -D- -o /dev/null https://10.7.0.1:8443/index.html | grep -i content-security-policy
```

Two ids that match mean the deploy landed and the checkout is what is being
served. Two that differ mean a deploy is pending or failed — and that is worth
knowing *before* asking the operator to check their phone header, because
"I force-closed and reopened" is not observable and confusing a fix that did
not work with one that never arrived has cost hours here.

You can also load that origin in a `Screen` and look at it. What you will get
is the pairing screen: the app has no saved state in a fresh browser profile,
so it asks for a bundle.

**Do not pair a browser to the live server, and do not go looking for a way
to mint a token for it.** Minting one needs root, which is the first hint.
The second is the reason: the project's security notes record that there is no per-device
capability — every enrolled device may launch, browse, chat, stop, remove a
session, approve, read and save files in any resident's working directory,
have a PDF served from there, start any app folder's command, and send
diagnostics recordings to the server — and that a resident is not sandboxed
from the operator.
An enrolment handed to a test harness is full authority over the operator's
real residents. The throwaway stack exists so that testing never needs it.
Pairing against the live server is something the operator does by hand, on
their own phone.

## The limits — read this before calling anything "confirmed on device"

This layer runs real WebKit with real geometry and real pointer capture, and
it has already caught defects nothing else here could. It is still not the
same as a phone, and three specific gaps are worth naming rather than
discovering by surprise:

- **Safe-area insets are not covered.** Nothing in this harness emulates the
  notch/home-indicator environment `env(safe-area-inset-*)` responds to; a
  desktop WebKit page and a real iPhone give different answers.
- **Web Push is not covered.** `PushManager` is absent from WebKit-on-Linux
  even on a secure, trusted origin — this was measured, not assumed, before
  this layer was built. A push-path defect can only ever be found on the
  actual device.
- **The iOS keyboard is emulated, not real.** WebKit-on-Linux has no
  on-screen keyboard, so `Screen.raiseKeyboard` fakes both things iOS does to
  a page: it overrides `height`/`offsetTop`/`pageTop` on the real
  `visualViewport` object and dispatches iOS's events, and it performs the
  reveal-scroll iOS decides from focus-time geometry (document scroll for
  real, pan as an `offsetTop` override). The keyboard-anchored story in
  `viewport.test.ts` is built on it and reproduced the operator's off-screen
  column before the fix. What remains unfaithful: no keyboard animation, no
  native caret-tracking during it, and the pan's exact target is inferred
  from the operator's report (the pan persists after the page reacts), not
  from any spec. `typing-survives` in `stories.test.ts` still covers the
  redraw mechanism behind the keyboard-dismissal bug. A keyboard *symptom*
  is only ever closed by the operator's phone.
- **A viewport offset left after a turn is emulated the same way.**
  `Screen.leaveViewportOffset(px, height?)` shadows `offsetTop` (and
  `height` when given) on the real `visualViewport` and dispatches `scroll`,
  the values a phone was recorded reporting after a turn back to portrait.
  It changes what the page is told, never what the browser shows, and it
  displaces no touch. The story in `viewport.test.ts` (*every screen is sized
  and placed by the same lock*) reads the lock's writes on each screen's root
  under it and under `raiseKeyboard`, and taps Back where it is drawn. Its
  screenshot is the layout viewport, with an empty band where the phone is
  modeled to show nothing and the screen whole below it, as the conversation
  sits under the same stub. It shows that every screen gets the
  conversation's writes, not that they repair a phone. `pageTop` is not
  stubbed. `lowerKeyboard` restores the getters.
- **A recorded viewport reading is applied the same way.**
  `Screen.applyReading({ height, offsetTop, scalePct, layout? })` shadows
  `height`, `offsetTop` and `scale` with the recorded values, 0 included,
  then, when the reading has a `layout`, resizes the page to it (after the
  getters, so the browser's own resize events already read the recording),
  then dispatches `resize` and `scroll` and waits one frame. It returns the
  modeled visible rows, `[offsetTop, offsetTop + height]`, or `[0, layout
  height]` when the height is 0 or less. Like `leaveViewportOffset`, it
  changes what the page is told and not what the browser shows.
  `lowerKeyboard` restores all three getters. `raiseKeyboard`,
  `leaveViewportOffset`, `applyReading`, `lowerKeyboard` and
  `dropKeyboardSilently` share one getter-defining helper in `screen.ts`, and
  the stories stub the viewport only through those five. The one exception
  is *a viewport that reports late is still caught*, which restores the
  getters inside the page two frames after the permission grant, a timing
  no round trip from the test can hit under load.
- **A turn is a real resize, not a stub.** `Screen.resize(896, 414)` and
  back change the layout viewport, so the text really re-wraps. The story
  *a turn keeps the text being read* (`viewport.test.ts`) brings a marker
  word to the first line of the conversation and of the reader and requires
  it within two line heights of the pane's top after each turn; it reads
  the marker as a text Range, never a fraction of a row. Before each turn
  it waits with `waitForScrollSettle`, whose `SETTLE_STILL_FRAMES` of still
  frames outlast the app's own settle (`QUIET_MS`), so the pane has noted
  its place. A phone's turn also changes the safe areas and runs an
  animation, which this does not reproduce.

**A result here is never "confirmed on device."** Reserve that phrase for
what an actual phone actually showed. This layer renders in real WebKit,
which is a strictly better claim than Chromium-rendered `check:targets` or
jsdom-rendered unit tests — but it is still not a phone, and conflating the
two is exactly the mistake that let a blank hairline strip pass everything
short of the operator's own eyes.
