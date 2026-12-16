# Security notes

Threat model, key handling, and dependency policy for `tunneld` + the PWA.
This is a prototype and is **not cleared for production**.


## Trust boundary: the dedicated resident host

The deployed server is a computer dedicated to residents. The operator has
chosen the **whole server**, rather than each resident process, as the trust
domain: residents run under the operator's Unix account and are trusted with
everything that account and its user service manager can reach. Project roots,
mount restrictions and narrower child roots remain useful guardrails against a
mistake, but they are not security boundaries between mutually hostile
residents. In particular, Tunel does not claim that its remote stop survives a
resident deliberately exercising the operator account's authority.

The security boundary is instead between this resident host and the operator's
personal computer and phone. Work is copied off the resident host through SSH
connections initiated by the personal computer. A repository or bare remote on
the resident host is still resident-controlled and is neither an isolated
backup nor evidence that a copy reached the personal computer. Anything copied
onto the resident host is readable by residents and may leave through the
host's ordinary internet connection; personal secrets do not become protected
merely because they arrived over an encrypted tunnel.

WireGuard peers are cryptographically authenticated but **not directional**.
`AllowedIPs` supplies routing and source validation; it does not distinguish a
new connection from a reply. The personal computer's firewall therefore
refuses new connections originating from the resident host. It may allow
replies on connections the personal computer initiated. A root-owned output
firewall on the resident host may duplicate that rule as defence in depth, but
it is not the trust anchor: root on this host could remove its own rule, while
it cannot remove the personal computer's firewall rule. SSH agent forwarding,
reverse forwarding, writable mounts from the personal computer, or a key held
on this host that the personal computer accepts would reopen a path in the
other direction and are outside this posture.

This decision does not retire boundaries that protect something outside the
resident host. Device enrolment and revocation, signed commands, Noise, deploy
authorization, and the browser sandbox still protect the phone and remote
control plane. Resource ceilings, output bounds and recoverable copies still
matter without a hostile resident: Isabelle, a build, or a mistaken command
can exhaust or erase a dedicated machine just as effectively.

## Client key storage and the IndexedDB extraction risk

The PWA holds two long-lived private keys in IndexedDB (`pwa/src/identity.ts`,
`store.ts`):

- the device **Ed25519** signing key (its public half is the `device_id`, and
  it signs STOP and the pairing proof-of-possession), and
- the device **Noise static** key (X25519) used for the encrypted transport.

These are stored as **extractable** key bytes. This is an accepted, and largely
unavoidable, risk for a browser PWA: WebCrypto non-extractable `CryptoKey`
objects cannot be used by the hand-written Noise/Ed25519 code that runs over the
vendored `@noble` primitives, so the raw bytes must be readable by same-origin
script. The consequence: **any same-origin script execution (XSS) can exfiltrate
the device keys.**

Mitigations in place:

- **Strict CSP** on every response from the HTTPS surface (`crates/tunneld/src/app.rs`):
  `default-src 'none'`, `script-src 'self'` with no `'unsafe-inline'` /
  `'unsafe-eval'`, same-origin-only `connect-src`, and `frame-ancestors`/
  `object-src`/`base-uri`/`form-action` `'none'`, plus `X-Content-Type-Options:
  nosniff`, `Referrer-Policy: no-referrer`, and `Cache-Control: no-cache`. This
  is the primary defense against script injection.
- **No secret is ever served over HTTP** — the keys live only in IndexedDB and
  never transit the wire, so there is no cached HTTP resource to steal. VAPID's
  *public* key (`/vapid-pub.txt`) is the only key-material URL and is public by
  design.
- The shipped bundle contains **no inline/`eval`'d script** and makes only
  same-origin connections, so the CSP needs no escape hatches.

### Key rotation and recovery model

- **Device key rotation / lost phone:** re-pair. Each pairing mints a fresh
  device identity (new Ed25519 + Noise + WireGuard keys); the old identity is
  retired by device revocation. Revocation removes the WireGuard peer first,
  then the Noise/signing identity and push state, then closes the device's live
  sockets. The phone path requires the separately installed root WireGuard
  helper; if that helper is unavailable, the command refuses without removing
  identity alone. The desk command can program the interface directly.
- **Server key rotation** (server Noise static, TLS, CA, VAPID, WireGuard): all
  live under the install prefix and are regenerated by re-running `tunneld
  provision` into a fresh prefix. Rotating the server Noise static or CA
  requires re-pairing every device (the QR bundle pins the server Noise key and
  carries the CA fingerprint).

## Resident workspaces, delegated work, and authority

An enrolled phone can address every resident; the working directory is a
workspace grouping, not a principal or a lock. Two independently launched
residents in one canonical directory have separate registry identities,
execution units, harness sessions, and trace channels. Starting into an
occupied directory requires an explicit confirmation because both residents
can write there. Removing a resident conversation removes its record and
trace history, not its directory or ordinary work files. A bulk removal is a
single bounded request but has per-resident outcomes, so it can partially
succeed; neither the UI nor the server treats it as an all-or-nothing
filesystem operation.

Independent children are separate residents. Their own units and trace
channels are the stop and conversation boundaries: stopping an owner does not
establish that a separately running independent child has stopped. Native
children are logical identities routed through an authenticated independent
execution owner, not separate processes or security principals. `owner-unit`
is asserted only when the versioned harness contract positively establishes
that scope. `remote` and `unknown` do not inherit the owner's stop guarantee.
Direct input and cooperative native cancellation are separate, measured
capabilities; an absent or unmeasured capability is not exposed as a control.
Unattributed native records stay in the owner's separate fallback view rather
than being merged into a conversation based on guessed identity.

Delegation does not mint authority from a child name or caller-supplied path.
The control plane checks the authenticated execution owner, compiled
confinement policy, and current registered policy revision. A write grant
first records desired authority and restarts the owner; only a replacement
registration matching that revision makes it effective. Until then the phone
uses conservative unknown/awaiting-registration wording. Grant cards render
the server-supplied execution-owner scope and consequence only: the current
authenticated MCP request has no trustworthy native-child-origin field, so
the app must not infer a wider or narrower authority from its route or prose.

Coordinator capability is explicit on an independent resident. It allows that
resident to discover and contact other residents through a correlated,
durable exchange; it is not implied by the resident's name or directory. A
message acknowledgement from the transport is not by itself proof that the
harness accepted or completed the message.

## Claude Code found running inside a resident

A Claude Code process a resident started with a shell command is shown as a
read-only row under that resident, and its conversation can be opened on the
phone. This widens what an enrolled device can read: **any default-location
Claude Code transcript whose session is running inside a resident, and whose
first recorded `cwd` matches that process's working directory**, can be read
from the phone with the unsigned `found_transcript` frame, authenticated by
the Noise session and the device's enrolment like `read`.

What bounds it:

- The session id comes from the process's own command line and must be a
  canonical uuid; the process must be in a running resident's unit, and its
  pid and start time are checked again at every answer, so a row whose process
  exited, or whose pid was reused, answers nothing.
- The transcript is opened by that uuid alone, descriptor-relative from the
  projects directory without following a link at any step, and served from
  that one descriptor; no pathname is opened again. Nothing outside
  `~/.claude/projects/<dir>/<uuid>.jsonl` is reachable, and the device-path
  interpreter (`resolve_within`) is not widened to reach it.
- A process whose environment names its own `CLAUDE_CONFIG_DIR` (or cannot be
  read), or that runs with `--no-session-persistence`, is answered `not_saved`
  and is never read from the default directory.
- The answer goes to the asking device alone and is never stored. A found row
  carries no control: no stop, message, approval, compaction or model switch.
  `tunneld` does not check the `model_id` inside a signed body, so a signed
  command naming a found id reaches the control plane; it is refused there,
  because no registry record and no connected shim has that id.

A resident can write under `~/.claude/projects` and can start a process with
any command line, so a resident could present a transcript of its own making
as a found session. Under the dedicated-host trust boundary, a resident's
trace and any found transcript it can author carry the same host-level trust;
neither is evidence independent of that resident.

## Reading the account's usage limits

`usage_limits` is a signed command, verified like a stop, although it writes
nothing and destroys nothing: each one makes the control plane start Claude
Code and Codex under the operator's own credentials, ask the one question each
answers before any turn, and kill the process group — on an answer, a refusal
or `DEADLINE_MS`. Unsigned, a captured frame would be a replayable stream of
harness starts. Repeats are bounded by the reading cache (`CACHE_MS`) and by
there being at most one check at a time. Every start is the lean one, with no
fallback to a full start: no settings source and no MCP configuration for
Claude Code; hooks, plugins, apps and every MCP server named in `config.toml`
turned off for Codex, which is not started at all when a server cannot be
turned off by name or the file cannot be read. Each runs in a fresh, owner-only,
empty folder made for that one check. **The boundary of that claim is the
user-level configuration**, which is what was measured to load nothing
(measured on 20 October 2026). Claude Code's managed
policy settings and any system-wide Codex configuration were not measured and
are not reached by those flags; where a machine has them, they apply to the
usage check as they apply to every other start.

`launch_models` is signed for the same reason. The Codex row makes the control plane
start Codex briefly under the operator's credentials, in a fresh, owner-only,
empty folder, with the same lean start, to read the model list the launch
wheel offers. The Claude row does the same with Claude Code, which answers its
model catalogue before any turn. Unsigned, a captured frame would be a
replayable stream of harness starts, though each row's answer is cached for
`CACHE_MS` so at most one start per harness happens per window.

Listing Ollama's models makes one outbound HTTPS request beyond the local
service: `tunel-cp`, and the Codex resident's shim when it starts, make a
`GET https://ollama.com/api/tags`. It carries no credentials and no body, and
the certificate and the host name are checked. It is bounded by
`OLLAMA_CATALOG_TIMEOUT`; when it fails, the local models are still offered.

## Dependency advisories

The Rust gate (`scripts/check-rust-advisories.mjs`) requires zero vulnerabilities
and zero advisory warnings, including unmaintained, unsound and yanked packages.
There are no ignored advisories or accepted exceptions. The npm gate fails on
any advisory severity as well.

### Resolved 1 December 2026: Ed25519 and Noise curve arithmetic

`RUSTSEC-2026-0620` affected `curve25519-dalek 4.1.3`: an arithmetic error in
its AVX-512 backend. On 4.x that backend is compiled only with a nightly
compiler, and the release build uses stable, so the shipped binaries did not
contain it. The two paths were `ed25519-dalek 2.2.0` (every signature) and
`snow 0.9.6` (the Noise handshake). The workspace now uses `ed25519-dalek 3`
and `snow 0.10`, and the lock resolves only the patched
`curve25519-dalek 5.1.0`, which fixes that backend. `5.0.0` would still be
affected. The comparison of accepted inputs below was made on the serial
backend.

What is accepted did not change. Point decompression, the canonical-scalar
check and the small-order checks behind `verify_strict` and `is_weak` read the
same in the old and new sources. Deploy, root and revoke approvals still use
`verify_strict`; device signatures still use `verify`. `legacy_compatibility`
stays off. A keys file and a signature recorded on the old crates are pinned
by a test: the file still loads, gives the same device id, and signs the same
bytes. Signing keys now come from `proto::identity::new_signing_key`, a 32-byte
seed from `OsRng`, because `ed25519-dalek 3`'s `generate` wants a newer
`rand_core` than the workspace uses. `snow 0.10` refuses a Noise key that is
not exactly 32 bytes, which `snow 0.9` zero-padded into a different key. The
wire and `PROTO_V` are unchanged.

The updater and the WireGuard helper are desk installs. They carry the old
crates until `scripts/install-updater.sh` and `scripts/install-wg-helper.sh`
are run again; mixed versions interoperate.

### Resolved 23 November 2026: URL parsing dependencies

`RUSTSEC-2026-0592` affected `url 2.5.8`; the lock now resolves the patched
`url 2.5.9`. The production path is `url ← isahc ← web-push ← tunneld`;
`reqwest` also uses it in tests. The update requires `form_urlencoded 1.2.3`,
replacing 1.2.2. That companion also reaches production through
`form_urlencoded ← serde_urlencoded ← axum ← tunneld`. Only these two packages'
versions and checksums changed; no manifest or advisory exception changed.

### Resolved 20 November 2026: Web Push signing dependencies

The operator included the previously deferred cryptography migration in the
warning cleanup. The old `rsa 0.7.2` (RUSTSEC-2023-0071) and reachable
`crypto-bigint 0.5.5` (RUSTSEC-2026-0387) exceptions have been removed.

`vendor/web-push` is one minimal, provenance-recorded patch of published
web-push 0.10.4. It retains the original Apache-2.0 license, HTTP client, error
classification and ece payload encryption. Its date parser uses httpdate 1.0.3,
and VAPID signing uses jwt-simple 0.13.0 with defaults disabled and pure-rust.
The lock resolves p256 0.14.0, crypto-bigint 0.7.11, superboring 0.1.18 and the
patched rsa 0.10.0; BoringSSL and chrono are absent. The exact original archive
checksum, omitted development files and local changes are in `UPSTREAM.md`.
Upstream private test-key resources are not included.

Compatibility tests cover existing OpenSSL SEC1/PKCS8 key imports, the same
public key, the original ES256 JWT header/claim shape, an independent OpenSSL
signature verification, subscriber payload decryption, TTL, HTTP Retry-After
and response error classes. No installed key, subscription or enrolment is
rotated. Automated compatibility is not evidence of a notification shown on
a physical phone; that remains part of private release acceptance.

### Resolved 30 October 2026: the `libz-sys` build script

- `RUSTSEC-2026-0418` affected `libz-sys 1.1.29`: its build script could
  leak the build environment. It reaches the graph only through `web-push`'s
  HTTP client (`libz-sys ← curl-sys ← curl ← isahc ← web-push ← tunneld`,
  `cargo tree -i libz-sys`), and was published after the last lock update.
  This host's builds were not exposed: the leak needs `cc >= 1.6.0`, and the
  lockfile pins `cc 1.3.0`. The compatible lock update resolves
  `libz-sys 1.1.31`, the patched release, and changes nothing else; no
  manifest changed. The `rsa 0.7.2` and `crypto-bigint 0.5.5` exceptions
  above are unchanged.

### Resolved 21 October 2026: WebPKI and the Vitest dev server

- `RUSTSEC-2026-0382` ("Certificate verification may accept distrusted
  intermediates") affected `rustls-webpki 0.103.15`, and `RUSTSEC-2026-0381`
  ("Bundled root certificates allow trust in distrusted emSign intermediates")
  affected `webpki-roots 1.0.9`. Both reach the graph only through `reqwest`, a
  test dependency (`cargo tree -i webpki-roots`). Both were published after the
  last lock update. The compatible lock update resolves `rustls-webpki 0.103.16`
  and `webpki-roots 1.0.10`; no manifest changed. The `rsa 0.7.2` exception
  above is unchanged.
- npm audit reported `GHSA-587h-7wmj-h5pm` (high), `GHSA-698v-4r3x-3vcv` and
  `GHSA-r825-w8mm-5pxw` (moderate) in `launch-editor`, through the `vite 8.2.1`
  Vitest installs for itself. That is a test-runner path and not part of the
  shipped PWA bundle. The lock now resolves that `vite` to `8.2.4`, outside the
  affected range, with its `rolldown` moving `1.2.3` to `1.2.14` as the new
  `vite` requires. No `package.json` changed, Vitest stays at `4.1.11`, and
  `npm audit --audit-level=high` reports no vulnerabilities.

### Resolved 17 October 2026: Rustls and Quinn

- `RUSTSEC-2026-0346` to `-0349` affected `rustls 0.23.45`, and
  `RUSTSEC-2026-0338` to `-0342` affected `quinn-proto 0.11.16`. Both were
  published after the last lock update. The compatible lock update resolves
  `rustls 0.23.46` and `quinn-proto 0.11.19`; no manifest changed. The
  `rsa 0.7.2` exception above is unchanged.

### Resolved: Rustls and npm dev tooling

- `RUSTSEC-2026-0285` affected `rustls 0.23.42` in the test/development
  dependency graph. The lockfile now resolves `rustls 0.23.45` and its
  compatible `rustls-webpki` update. The existing `rsa 0.7.2` exception above
  remains; it is a separate dependency and was not changed.
- The first npm audit reported `GHSA-82fw-gwwq-j7x9` in
  `@vitest/mocker 4.1.10` and `GHSA-68fv-2mgg-jv7q` in
  `source-map-js 1.2.1`, both on development/build-only paths. The compatible
  lock update pins Vitest to `4.1.11` and resolves `source-map-js 1.2.2`;
  `npm audit --audit-level=high` now reports no vulnerabilities. These packages
  are not part of the shipped PWA bundle.

## Root commands

A resident may ask the root updater (`tunel-updated`) to run one command as
root. The request reaches the updater on its staging socket, which a resident
can open on purpose. The card reaches the phone on the card socket, which a
resident cannot open. Only the phone's approval can run anything.

- **The deploy key and its PIN are root on this computer.** They already
  were for anything a deploy bundle installs, because a bundle installs
  root-run binaries. A root command makes that direct. Guard the PIN as such.
- **What the approval binds.** The deploy key signs a string made from the
  request id, the argument vector and the working directory, verbatim, under
  an action word distinct from a deploy's, so a deploy signature can never
  approve a command or the reverse. The updater rebuilds that string from its
  own record of the request, never from what the phone sent. A request id is
  fresh and consumed on use, so one approval runs one command once.
- **The session on the card is a label, not a boundary.** It comes from the
  asking process's cgroup. What matters is that the phone approves exactly the
  argument vector and folder it shows.
- **The command runs unconfined, as root, by design.** It runs as a transient
  system unit, outside the updater's own sandbox, because an install that
  could neither download nor write would be useless. The argument vector is
  passed unchanged with `--expand-environment=no`, so `$X` and `%h` are not
  expanded, and no shell is involved unless the command names one. Stdin is
  closed, output is capped, and a wall-clock ceiling ends a runaway.
- **Output is written by the unit, not carried by the client.** The unit
  reads nothing and writes its standard output and error to two files in the
  updater's store directory on disk (`ROOT_STDOUT_FILE`, `ROOT_STDERR_FILE`). The
  updater creates each file empty and owner-only before the run, so a
  command's output is never readable by another account; the next run
  truncates them and nothing removes them. `systemd-run --wait` is kept only
  for the exit status, so an updater restart during a run no longer breaks
  the command's output. That claim is read off the code and has not yet been
  measured on the installed unit. A command that prints without bound is
  limited by the disk and the wall-clock ceiling, not by memory.
- **One request at a time, and never beside an install.** The unit has a
  fixed name, so a second run cannot start while one is active, even after the
  updater restarts.
- **The request lives as long as the resident is waiting.** If the asking
  command ends, the card is withdrawn and nothing runs.
- **Taking it back.** `tunel-updated untrust <fingerprint>` at the desk
  removes a pinned deploy key, and revoking the device removes its access to
  the tunnel. Neither stops a command that is already running. Stopping one is a desk
  action that needs root: `sudo systemctl stop tunel-root-command` from a host
  terminal. A resident cannot do it, because `sudo` does not work inside one.
  This command has not yet been exercised on an installed unit.

## The app server serves the signer

`tunneld` serves the app that holds the deploy key and asks for its PIN. A
fully compromised `tunneld` could therefore serve signing code that shows one
command or build and signs another, or that captures the PIN as it is typed.
This applies to deploys and root commands alike. The updater's independent
verification (it rebuilds what was signed from its own record) protects
against a compromised relay running honest app code. It does not protect
against a compromised app server, because the code doing the signing is the
code that server chose to send. This is open and not addressed.

## Previews of files a resident wrote

A PDF in a resident's working directory can be shown on the phone. It is
served as its own HTTP response at `/preview/<token>` — a bearer capability
minted per ask, redeemable inside a short window — under a policy of its own
(`PREVIEW_CSP_PDF` in `crates/tunneld/src/app.rs`), and the app fetches those bytes
and draws them in its own sandboxed viewer frame.

**A PDF is the only thing a preview serves.** `tunel-cp` decides from the
file's first bytes, not its name, and mints nothing for a file that does not
begin as a PDF. `tunneld` checks again rather than trusting the sender: the
handoff socket is reachable by a resident on purpose, so it refuses a handoff
naming any other kind, and the response is labelled `application/pdf` with
`x-content-type-options: nosniff`. A page a model wrote is therefore never
served from the origin that holds this device's enrolment key. A page is opened
as an app instead, on an origin of its own (see *Apps*).

The phone draws that PDF itself, in an in-app viewer: a frame with
`sandbox="allow-scripts"` (an opaque origin, with no storage and no `/ws`)
whose page also carries `sandbox allow-scripts` in its own CSP
(`VIEWER_CSP`), `script-src 'self'`, and `frame-ancestors 'self'`. Four fixed
files are served for it and nothing else. The app fetches the bytes from
`/preview/<token>` and posts them to the frame, so bytes a resident wrote are
parsed by pdf.js with no access to the app's origin. The `/preview/` response's
own policy is `default-src 'none'`, `form-action 'none'`, `base-uri 'none'`
and `frame-ancestors 'self'`, with no `sandbox`.

The signed `preview` action still accepts a `scripts` field, which an installed
app from before this change may send. It is read and ignored.

## Saving a text file from the phone

An enrolled device may write any text file in a resident's working directory
(`write_file`, signed). It writes only an existing regular file the operator's
account can write and never creates one. The path goes through the same
resolver as a read, so it cannot leave the working directory by `..`. The file
is replaced only if it still has the hash the phone loaded, under one write
lock, and the size is bounded by `EDIT_MAX_BYTES`. This is part of the
capability set that revoking a device takes back, with the rest.

## Phone diagnostics

An enrolled device may create files in one directory beside the trace store
and cause old recordings there to be deleted (`diagnostics`, unsigned,
authenticated by the Noise session). The app sends recordings only while its
recording switch is on, but the switch is not sent to the server, which
accepts pieces from any enrolled device. Both are bounded: the size of one
file, the total size and the number of files by `Caps::SHIPPED`, and the rate
at which pieces are accepted by the admission constants in
`crates/tunel-cp/src/daemon/diagnostics.rs`. Unlike `write_file`, which only
replaces an existing file, this capability creates files, but only in that
directory and only with a fixed name shape.

Recordings hold references to what was on screen and the text typed into the
composer, a card answer or search, and, for each touch start, where on the
screen it landed, as rounded CSS-pixel coordinates. They also hold two
kinds of geometry sample, which carry rounded rectangles, numbers, booleans
and closed names only, and no text: a `layout` event (the layout and
visual viewport sizes, the screen's name from a fixed list and its file
kind, the rectangles of the screen's column, header, Back, focused field
and any sheet, the focused field's `data-` name, whether Back's centre hits
Back, and the scroll positions), and a `touch-sample` event in the frame
after each touch start (the touched control's `data-` name and rectangle,
and whether the touch point hits it). A tap on a row in the explorer (a file
or a folder) is named after the row (`data-entry`) and carries the row's
path, a path reference of the same kind as an open file's. The editor's
focus is noted under the name `data-editor-host`, with no text, and its
`layout` field rectangle is the caret's. A Back's `action` event carries
what the Back did, as a word from a fixed list (`outcome`: it left, it saved first, it
was ignored during a save, a conflict was open, or it was held by another
guard). The recorder excludes secrets at the
source: it never reads a password field, a secret answer or the pairing
screen, so the deploy PIN and pairing codes are never sent. Residents can
read the recordings, which is consistent with the dedicated-host trust
boundary above. They never leave the server. This is part of the capability
set that revoking a device takes back, with the rest.

## The sandbox: `tunel-sandbox`

Each resident and each app runs as a transient user unit. Its write boundary
is built by a small program, `/usr/local/bin/tunel-sandbox`, which is the
unit's command and starts the real target. systemd still owns the unit, its
cgroup, its ceilings and the stop path. The sandbox builds the view that
systemd's own namespace properties gave before: the whole filesystem
read-only except the paths the launch names, nested read-only pins, hidden
paths, private `/tmp` and `/var/tmp` backed by the host’s `/tmp` filesystem, and a read-only cgroup
tree. It does not fork the target. It executes the target in place, so the
sandbox process itself becomes the target and stays the unit's main process.
For apps it also starts a short-lived readiness helper, which confirms that
the app started. The server needs systemd 254 or later, because the launch
uses `systemd-run --expand-environment=no` and the helper uses `NOTIFYACCESS=`.

Each launch owns fresh backing under a mode-0700 root
`/tmp/tunel-sandbox-<uid>-<SHA256 of canonical store pathname>`. The root and
unit parents must be real directories owned by the operator with mode 0700;
unsafe pre-existing paths are refused without repair or traversal. A local
account can deny a launch by pre-creating that predictable root. This is a
local denial of service within the dedicated-host trust boundary.

The desk installer publishes a mode-0644 system tmpfiles exclusion for that
UID. Launches and phone staging refuse unless the effective system
configuration contains the exact plain lowercase `x` rule and no conflicting
namespace rule. This preserves backing through age-based cleanup and CP
restarts; explicit administrator `r`/`R` removal remains outside the guarantee.
Only confirmed-gone units lose their backing, including legacy store backing;
live or unknown units retain it. A rollback to an older CP can leave new
backing until the next new CP or boot. No live backing is migrated.

**Why it exists.** On Ubuntu 24.04 an unprivileged program may not create a
namespace unless an AppArmor profile allows it. The installer loads a
short profile for this binary only (`deploy/apparmor/tunel-sandbox`).
It grants the `userns` permission and nothing else, and it is not confined
otherwise. The system-wide setting
`kernel.apparmor_restrict_unprivileged_userns` stays at its default.

**What this means for the host.**

- Any local process that can run `/usr/local/bin/tunel-sandbox` gets
  namespaces. The binary is installed mode `0750`, owned by root, with the
  operator's group. Other accounts cannot run it. The profile has the same
  shape as the ones Ubuntu ships for Chrome.
- The harness (Claude Code or Codex) runs with the sandbox's label and its
  `userns` permission. This is deliberate, so that the harnesses' own
  sandboxes keep working inside a resident. Measured on a stock Ubuntu 24.04
  VM with the restriction on: `bwrap`, Anthropic's sandbox runtime and Codex's
  sandbox each built their own namespaces inside the view and enforced
  their own limits. Those were component runs. The full harnesses were not
  run in the VM.
- An app can talk to systemd's notification socket until the sandbox has
  confirmed that the app started. Within that short window an app that
  does so can relabel its own main process. Stopping an app still stops the
  whole unit, and Tunel does not read an app's main process. This edge is
  accepted for apps. Residents do not have it.
- The opening prompt of a prompted resident reaches the unit through a
  credential directory that systemd 255 keeps as a plain directory. The
  sandbox hides that whole tree from every resident and app, and gives the
  owning resident only its own directory. This stops other residents and apps
  reading it. It does not stop a plain process of the same user that runs
  outside any sandbox, which can read it.
- The mount view is private. A drive or folder mounted on the host after a
  resident started does not appear inside it. A harness installed after a
  resident started is not writable inside that resident. A harness that is
  not installed is skipped, but the resident's own harness directory must
  exist.
- The registry file is hidden from residents and apps, but the hide holds only
  until the control plane first saves the registry. A save writes a new file
  and renames it over the old one, and a rename onto a mount point removes
  that mount in the other namespaces. After that, units can read the file
  (they still cannot write it). Measured on a stock Ubuntu 24.04 VM, and the
  same loss was measured with systemd's own `InaccessiblePaths=` before this
  program existed. This is a known gap and is left as it is. Every other hide
  held, including the directory hides.
- Reading another process's root through `/proc/<pid>/root` was tried from a
  sandboxed resident and from a sandboxed app. Entering a nested namespace to
  change a hide was tried from a sandboxed resident only. Both were measured
  on a stock Ubuntu 24.04 VM and neither gave a way out.

**Fail closed.** The control plane checks the sandbox's interface version
before every launch. A missing, older or unusable sandbox is refused with one
sentence, and nothing is started unconfined. The same sentence appears on a
launch, a pick-up, an app open and an approval row. The sentence is: "The
sandbox on the server is missing or out of date. Run the installer again at
the desk." The policy file the sandbox reads is versioned and strict. An
unknown version, an unknown line or a malformed path is refused.

**Install.** Only the desk installers (`install.sh`, `scripts/update-deploy.sh`)
install the sandbox and its profile. A phone-approved update never carries
them. Both installers check the new profile first. If loading it or the
interface check fails, they put the previous sandbox back, or on a first
install remove what they added, and they restart nothing.

## Apps

A folder in a resident's working directory that holds `tunel-app.toml`, or a
lone page, can be opened on the phone as an app. `tunel-cp` starts it, and
`tunneld` relays its own origin, `https://<tunnel host>:<port>`, to the port it
listens on at loopback. This widens what an enrolled device can do in three
ways.

**An enrolled device can start any app folder's command.** The command is
whatever a resident wrote into the manifest, run under the operator's account.
`open_app` is a signed command, verified like a launch. What bounds the
process is the app confinement (`app_run_argv` in
`crates/tunel-cp/src/app/launch.rs`): a transient user unit with the whole
filesystem read-only except the manifest's `writes`, the control plane's
paths inaccessible (its sockets, registry and store, **the adapter socket
itself**, and the updater's `stage.sock`, which a resident may reach on
purpose but an app has no reason to), a private `/tmp`, the resident
ceilings, and the sandbox described above, which refuses to start an app
that cannot get its write boundary. Its arguments are passed as written: no variable is
expanded in them. The confinement is a resident's, narrowed; it is subject
to the dedicated-host trust boundary above: a process running as the operator
can reach the operator's own user manager, so the namespace is an accidental
write guardrail rather than protection from hostile code on this host. A
`writes` entry is checked for containment when the manifest is read; a
resident that later swaps an entry for a symlink leading outside the folder is
not caught. That residual race is accepted for the same reason. Without systemd
(`--no-systemd`, the test stacks), an app is a plain child process with
**no confinement at all**.

**An app's pages run with network and storage on their own origin.** The
phone frames an app with `sandbox="allow-scripts allow-same-origin
allow-forms allow-popups allow-modals allow-downloads"` and never
`allow-top-navigation`. `allow-same-origin` grants the app *its own* origin,
which differs from tunel's by port, so an app cannot read the phone's storage
or keys. But an app page may fetch, open WebSockets, keep
local storage and IndexedDB, open popups and download, all on its own origin.
The phone writes that sandbox only for an origin on the page's own host, on a
port in the app range, and not the page's own origin
(`isFramableAppOrigin`, `pwa/src/views/app-frame.ts`). The app document's
`frame-src` allows any port on the tunnel host; the range check and the relay
(which listens only on the app range) are what narrow that.

**Cookies are shared across ports on one host.** A cookie does not carry a
port, so every app on the tunnel address, and tunel's own page, can read and
set each other's cookies. No app may rely on a cookie for isolation from
another app, and **tunel sets none**: its own enrolment lives in IndexedDB,
which is partitioned by origin, port included.

What bounds the relay (`crates/tunneld/src/app_relay.rs`): it listens only on
ports in the app range, accepts only peers in `<subnet_base>.0/24` or on
loopback, negotiates no ALPN protocol but `http/1.1`, bounds each TLS
handshake and the connections open to one app, and parses and rewrites
nothing, so no HTTP implementation runs in the daemon that holds every device
key. Before an app is shown, `tunel-cp` refuses it if it listens on any
address beyond loopback, and stops it. **The app ports are in
`deploy/wg0-firewall.sh`**, which accepts 8080, 8443, 9443 and the app range
8600-8799 only on `wg0` and loopback and drops them on other interfaces; the
relay binds the tunnel address and filters peers itself, and the firewall's
defence in depth covers these ports too.

Measured in WebKit at iPhone metrics (`pwa/test/device/stories-apps.test.ts`):
an app's page paints in its frame, and what it stores is still there after
Back and a reopen within one live browser context, except that a page
folder's storage is cleared when an app reclaims its address. Not yet
confirmed on device, and not shown across a browser restart.

**Since this round an app address's storage can pass from one folder to
another.** These residual cases are accepted. A `[serve]` app given a port a
page folder held before inherits that page's storage, because only tunel's own
static server clears. The clearing page's fallback timer can reload after only
a partial clear. A first load that is dropped after the one-shot was spent
clears nothing. Service workers are not unregistered. After a corrupt
`apps.json`, every newly handed-out port clears once. Each result is only
"confirmed in simulator (WebKit, iPhone metrics)".

**tunel never asks for anything to be typed inside an app.** A page can draw
a convincing copy of tunel's own screens, and an app has a network.

## WireGuard-only topology

The tunnel runs on two independent layers. The **application layer** (Noise
XX pairing + IK resume, over HTTPS) already encrypts and authenticates all
data end to end. **WireGuard** sits underneath purely for reachability: it lets
the phone reach the server from any network without the app's ports being
exposed to the internet. It adds no secrecy of its own.

Network posture:

- The only public listener is `51820/udp` (WireGuard). It does not respond to a
  packet lacking a valid peer key.
- `8443` (HTTPS: PWA + `/ws`) and `8080` (`GET /ca.crt`) are bound to the wg
  address `10.7.0.1`, reachable only inside the tunnel; `9443` (control)
  binds loopback only and is unreachable off-host regardless. All three, and
  the app range `8600-8799`, are additionally dropped on every non-`wg0`
  interface (`deploy/wg0-firewall.sh`) as defense in depth.
- The daemon is ordered after and bound to `wg-quick@wg0`, since it binds an
  address that exists only while the interface is up.

Device enrollment is two ordered steps: `tunneld wg-enroll` provisions the
WireGuard tunnel out-of-band (QR into the WireGuard app), then all Noise pairing
runs over that tunnel — including the first pairing, so enrollment works from
cellular.

Simplification (single-user, self-hosted): `wg-enroll` mints the client's
WireGuard keypair server-side, the same trust model the previous in-band
delivery used. A future hardening lets the phone generate its own key and relay
only the public key back, so the client private key never leaves the device.

Changing the certificate SAN to the wg address regenerates the local CA and TLS
cert; devices re-install the CA profile and re-pair. This retires any prior
enrollment by design.
