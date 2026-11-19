# tunel — thin tunnel (core)

Server-side core of the thin tunnel (see `docs/` for the security notes).
Workspace: `proto` (shared protocol), `tunneld` (daemon), `tunel-cp`
(control plane: registry, trace store, stop path), `tunnel-cli` (test
client), `client-core` (client lib), `tunel-updated` (phone-approved root
updater), and `tunel-wg-helper` (root WireGuard peer-removal helper).

Plus `pwa/` — the browser PWA `tunneld` serves to the phone (TypeScript, no
framework; vendored Noise/crypto; built with `esbuild`). It's a separate npm
workspace, not part of the Cargo workspace.

## Build and test

The supported JavaScript runtime is Node.js 22. CI uses stable Rust with the
`rustfmt` and `clippy` components. On a clean clone, install the CI-equivalent
one-time prerequisites before running the gate:

    rustup component add rustfmt clippy
    npm --prefix pwa ci
    npm --prefix pwa run install:browser  # locked Playwright 1.62.1: chromium-headless-shell, webkit
    sudo npm --prefix pwa run install:browser:ci  # webkit's system libraries (root; not needed by the other browser)
    cargo install cargo-audit --version 0.22.2 --locked
    cargo install cargo-nextest --locked

Run the canonical quality gate before making a full-quality claim, a merge
to `main`, or a deploy:

    make check-everything

It executes every Rust, PWA, real-browser, and dependency-advisory gate, with
the PWA **walkthrough** prerequisites mandatory rather than silently skipped,
and prints a final manifest naming each gate, its result and its wall time.
Rust tests run under `cargo-nextest` (`cargo install cargo-nextest --locked`),
which the gate requires. A successful `make check-everything` is the
repository's full quality claim.

While working, run only the gates your changes can affect:

    make check-affected            # against the merge base with main
    make check-affected BASE=HEAD~3

A change to prose alone runs nothing; a path the selector does not know runs
everything. `check-affected` is not a full-quality claim.

For the innermost loop, run one crate's tests through the runner:

    scripts/run.sh -- cargo nextest run -p <crate>

`scripts/run.sh` runs any build or test one at a time per repository, under a
memory cap, and keeps a log of the run (`scripts/run.sh --help`). Both `make`
targets go through it. The cap needs a systemd user manager; on a host without
one, set `TUNEL_RUN_ALLOW_UNCAPPED=1` to run without the cap.

Targeted debugging examples, each a build or test through the runner:

    scripts/run.sh -- cargo nextest run --workspace
    scripts/run.sh -- npm --prefix pwa test
    scripts/run.sh -- npm --prefix pwa run build           # -> pwa/dist, what install.sh stages into pwa_dir
    scripts/run.sh -- npm --prefix pwa run check:targets   # real-browser layout gate
    scripts/run.sh -- bash -c 'cd pwa && npx vitest run test/walkthrough'
    scripts/run.sh -- make asr-unit       # hermetic local-dictation tests; no GPU/model load
    node scripts/check-rust-advisories.mjs   # an advisory lookup, not a build or test

The Rust advisory command has one guarded exception: `RUSTSEC-2023-0071` has
no patched release in the transitive Web Push dependency. Tunel's real VAPID
path is P-256/ES256, and the gate accepts that advisory only while its identity
and the sole `tunneld -> web-push -> jwt-simple -> rsa` dependency chain remain
exact. Any graph or advisory change intentionally fails the gate and requires
review or removal of the exception.

The installer's root/live-WireGuard paths are reached by the hermetic suite
only via `--dry-run`: `wg-enroll`'s real `wg set` (and the rollback that must
undo the `wg0.conf` append when it fails) and the firewall ruleset actually
loading. `smoke-root.sh` covers both inside a throwaway network
namespace, leaving the host's interfaces and nftables untouched — see the usage
block at the top of that script.

`smoke-resident.sh` covers the other thing the suite cannot assert: that a stop
really ends a real resident. It launches residents into the invoking user's own
`--user` systemd manager and kills them there, so it needs no root — the same
account and privilege level a phone's stop request reaches through the control
plane.

### Local dictation backend

The optional `tunel-asr` service is installed explicitly at the server desk:

    DRY_RUN=1 PREFIX="$(mktemp -d)" ./scripts/install-asr.sh
    ./scripts/install-asr.sh

The first command only renders a preview beneath its caller-supplied prefix.
The real command creates or updates the pinned `tunel` micromamba environment,
downloads only the locked Distil-Whisper snapshot files, verifies their hashes,
and installs/restarts the operator's user unit. It reads the existing control
plane `store_dir` from `/etc/tunel/cp.toml` unless `TUNEL_CP_CONFIG` names a
different config. This model, Python environment, and service are deliberately
outside the phone-approved deploy bundle; installing them is never a phone
side effect. See `asr/THIRD_PARTY.md` for provenance and licenses.

## Install on a server + install Tunel on an iPhone or iPad

A real deployment — CA/TLS/WireGuard/VAPID material, the systemd units, dyndns —
installs in two phases. Build unprivileged, then install as root with the
prebuilt artifacts: `install.sh` refuses to build as root, because `cargo build`
and `npm ci` execute every dependency's build scripts. The server needs
systemd 254 or later.

    cargo build --release -p tunneld -p tunel-cp -p tunel-updated -p tunel-wg-helper -p tunel-sandbox
    npm --prefix pwa ci && npm --prefix pwa run build

    sudo TUNNELD_BIN=$PWD/target/release/tunneld SKIP_PWA_BUILD=1 \
         PREFIX=/etc/tunel WG_ENDPOINT=<your-dyndns-host>:51820 \
         BROWSE_ROOT=/home/you/Programs \
         ./install.sh

`WG_ENDPOINT` is required: it is what the phone's WireGuard client dials from
*outside* the tunnel, so it must be a public host plus the UDP port forwarded to
this machine.

`BROWSE_ROOT` is optional and **off by default**. It is the one directory tree a
paired phone may browse and start a resident in; with no value, `browse_root`
stays commented out in `cp.toml` and both the `browse` and `launch` frame kinds
refuse. A deployment that has not chosen a root cannot be launched into from a
phone at all, and upgrading never grants that by accident.

`browse_root` bounds the picker and not everything. A resident's *own* working
directory is readable from the phone wherever it is, so a session started at the
desk with `tunel-cp start --dir <anywhere>` makes that tree readable to every
enrolled device — see "Reading a resident's files from the phone" below.

Every other variable is documented in the `Env vars:` block at the top of
`install.sh`; `DRY_RUN=1` with a scratch `PREFIX` renders the files without
touching the system.

For ordinary phone controls, **enrolment is the only per-device capability
boundary**: any enrolled phone may launch, browse, chat, stop, remove a session,
choose which sessions notify it, answer a resident's approval requests, and
read any file inside any resident's working directory. Approving a software
deploy has one additional boundary: the phone must hold a separate deploy key
whose fingerprint an operator has pinned at the desk. Removal is the one action
that cannot be undone — it deletes the session's record and transcript, and
never touches the working directory or anything in it. Enrol a device you would
hand the machine to.

The installer then prints the steps it cannot do for you: the router
port-forward, and adding each phone or tablet with `sudo tunneld add-device`.

### The two root components: the updater and the device-removal helper

Two parts of Tunel run as root and are installed only from a terminal on the
server, never by a phone deploy. This is deliberate: a phone deploy cannot
replace the programs that check it, so a bad build cannot ship itself.

- **`tunel-updated`** installs phone-approved deploys and rolls one back if no
  device reconnects to it. `install.sh` installs it.
- **`tunel-wg-helper`** lets a phone remove a device completely, including its
  WireGuard entry. `install.sh` installs it too. If that step fails, the
  install still completes, and the installer prints the command to retry:
  `sudo scripts/install-wg-helper.sh`. Without the helper, removing a device
  from a phone answers that the helper is unavailable, and nothing is removed.

After pulling a new version of Tunel, a phone deploy updates everything else.
These two are updated from the server's terminal, after building:

    cargo build --release -p tunel-updated -p tunel-wg-helper
    sudo scripts/install-updater.sh
    sudo scripts/install-wg-helper.sh

`install-updater.sh` takes the account that runs `tunel-cp` from `SUDO_USER`;
name another with `sudo OPERATOR=<account> scripts/install-updater.sh`. It
refuses `root`, and refuses an updater binary that predates the `--operator`
flag.

Both scripts can be run again safely. `install-updater.sh` puts the previous
configuration back if the tunnel does not come up again. Before a release that
turns on the control-plane peer check, `scripts/preflight-cp-peer-check.sh`
(no root needed) says whether this machine would pass it.

### Install Tunel on an iPhone or iPad

Do this once for each device. Have the device in one hand and the server
terminal in front of you, then run one command on the server:

    sudo tunneld add-device

It walks through six steps and waits at each one for what it can see. Press
Ctrl-C at any time to stop. Nothing is left half set up.

1. **Name.** Type what the device should be called, for example iPad. This is
   the name Settings shows for it.
2. **WireGuard.** WireGuard is a VPN app. It gives the device a private,
   encrypted connection to the server. Install the official
   [WireGuard app](https://apps.apple.com/app/wireguard/id1441195209), tap +,
   choose Create from QR code and scan the code the terminal draws. Name the
   tunnel Tunel, allow the VPN and turn the tunnel on. The command waits until
   the device connects, then says Connected.
3. **Certificate.** In Safari, open the address the terminal prints
   (`http://10.7.0.1:8080/ca.crt` on a default install) and allow the download.
   Install the profile from Settings, then turn on full trust for tunel local
   CA under General, About, Certificate Trust Settings. Installing the profile
   and turning on full trust are two separate steps, and both are needed. Press
   Enter when done.
4. **App.** In Safari, open `https://10.7.0.1:8443`, tap Share, then Add to
   Home Screen, then Add. Open Tunel from the Home Screen, not from the Safari
   tab. Press Enter when done.
5. **Pairing.** The app shows Pair this device and a six digit code. Type that
   code at the terminal. Three wrong codes end the pairing.
6. **Deploy key.** A deploy key approves Tunel updates from the device. Answer
   yes to set one up now. On the device, open Settings, tap Set up deploy key,
   choose a PIN and tap Create key. The device shows a fingerprint. Type it at
   the terminal, which trusts that key.

The command ends with Done. To set up the deploy key later, for a device that
is already paired, run:

    sudo tunneld add-device --key-only

Each device gets its own WireGuard entry. Never reuse another device's
WireGuard configuration.

#### If the terminal was killed

Ctrl-C removes the WireGuard entry the command made. A terminal that was closed
or killed before pairing cannot, and the entry stays. Its key is the
`PublicKey` line under the device's name in `/etc/wireguard/wg0.conf`, and the
command prints it whenever a removal fails. To remove that entry, run:

    sudo tunneld wg-revoke --config /etc/tunel/tunneld.toml --peer <key>

Add `--wg-conf <path>` if the server's WireGuard config is not
`/etc/wireguard/wg0.conf`.

#### Without add-device

On a server whose `tunneld` predates `add-device`, the steps are separate
commands:

1. `sudo tunneld wg-enroll --config /etc/tunel/tunneld.toml --label <name>`
   prints a QR code. Scan it into WireGuard as in step 2 above.
2. Install and trust the certificate, then add the app to the Home Screen, as
   in steps 3 and 4 above.
3. `sudo tunneld pair --config /etc/tunel/tunneld.toml` prints a pairing text.
   In the app, tap Paste from the computer instead, type a name, paste the
   complete text after `payload:` and tap Pair. The text works once and
   expires, so run the command again if it was not used in time.

#### Open Tunel later

1. Open **WireGuard** and turn on the saved **Tunel** tunnel.
2. Return to the Home Screen and tap the **Tunel** icon.
3. Wait for the live indicator and the session list. The build id in Settings
   tells you which version of the app is running.

If the page cannot be reached, check the WireGuard switch first. If Safari
shows a privacy warning, check both certificate steps. If the app shows Pair
this device again, its local data is gone. Its WireGuard tunnel still works,
so pair it again with step 3 of Without add-device.

Apple documents the current iOS and iPadOS menu paths for
[installing a downloaded profile](https://support.apple.com/102400),
[trusting a manually installed root certificate](https://support.apple.com/102390),
and adding a web app to the Home Screen ([iPad guide](https://support.apple.com/guide/ipad/ipad8f1f7a29/ipados)).

### Workspaces and delegated conversations

A workspace groups residents by their canonical working directory; it is not
the conversation identity or an exclusive lock. Another resident can be
started in an occupied directory; the launch screen notes that the workspace
already has a resident, and nothing more is asked. The residents still have
distinct IDs, harness sessions, execution units, and trace channels. The Workspaces screen opens a single resident directly and lists
every resident of a larger group on the group's card.

An independently spawned child is a separate resident with its own execution
unit and trace. The Spawned view keeps the parent's and child's transcripts
separate. A hard Stop targets the resident whose unit is being stopped; it
does not imply that an independent child in another unit has stopped. Stop
that child separately. Native children are different: they are logical
conversations authenticated and executed through their owner, not independent
units. Their scope and controls are advertised only from measured harness
capabilities; an unmeasured native conversation has no direct-input or
cooperative-cancel control.

The plural Remove flow confirms record/history removal and explicitly says
workspace directories and work are untouched. It is one bounded request with
per-resident results, not a transaction: a refusal can leave some selected
records in place. Individual child removal is available from that child's
conversation header after it is stopped or terminal. Neither operation
removes a directory or edits ordinary files.

Coordinator launches currently require a compatible Codex installation; the
server checks its installed version before creating the requested directory
or registering a resident, and refuses unsupported coordinator requests before
those side effects. A resident given the coordinator capability can discover
and contact other residents through the coordinator tools. A write-grant
approval expresses desired authority only; the phone does not call it effective
until the replacement registers with the matching policy. If the registered
outcome is not known, the UI says so. The authenticated MCP path currently
identifies the independent execution owner, not a trustworthy native child
origin, so the write-grant card shows only the scope and consequence supplied
by the server; the phone does not infer additional authority from child names
or prose.

### Reading a resident's files from the phone

An open conversation carries a folder button in its header. It opens a file
explorer **rooted at that resident's own working directory** — not at
`BROWSE_ROOT` — and nothing above that root is reachable from it.

- Tap a folder to go into it, the row at the top of the listing to come back up.
- The path box above the listing is editable. Tap it and type or paste a path
  relative to the session's directory; Return goes there, Escape puts the path
  of the directory on screen back. A path naming a file opens the reader, one
  naming a directory lists it — you do not have to say which it is.
- A file opens wrapped, at the top, with no controls at its foot. The rail down
  the side is how you move through it: drag the ball, and only the window under
  it is fetched. A file of any size is read this way; nothing is ever sent
  whole, and a file with no line breaks at all reads the same as any other.
- Long listings are cut at 500 names and say how many were left out. A file that
  is not text is named but not opened, decided by what is in it rather than by
  its extension.
- It is **read-only at every layer**: no writing, no rename, no delete, no
  creating anything. The only thing the app can create in a resident's tree is
  the directory a launch makes.
- Where you were is remembered per conversation and survives force-closing the
  app.

### Codex on Ollama

A session can run Codex on a model that Ollama serves on the same computer. Install Ollama, pull a
model (for example `ollama pull qwen3:0.6b`), and choose **Ollama** when launching. The
launch picker lists the models Ollama has on this computer, and the cloud models at ollama.com, which
appear without a pull. The session's own model sheet lists the same when the session starts, so a
model pulled later appears there in the next session.

Ollama sessions start Codex without hooks, plugins, apps or your other MCP servers, to keep each prompt small.

A local model needs a larger context window than Ollama's default. At the default, Ollama serves a
window small enough to truncate Codex's own instructions, so the model answers badly or not at all.
Start the Ollama service with a larger `OLLAMA_CONTEXT_LENGTH`. On a systemd install, run
`sudo systemctl edit ollama` and add

    [Service]
    Environment="OLLAMA_CONTEXT_LENGTH=32768"

(32768 is an example, so pick a value your memory can hold), then `sudo systemctl restart ollama`.

### Updating an existing install

Use an update path to ship a code change. Re-running `install.sh` over an
existing prefix preserves the CA, WireGuard key and VAPID key unless
`REPROVISION=1` is set, but it is the whole-host provisioning path rather than
the bounded code-update path.

From a resident, or from an unprivileged operator shell, build and stage the
fixed phone bundle:

    cargo build --release -p tunneld -p tunel-cp -p tunel-sandbox
    npm --prefix pwa run build
    scripts/tunel-stage.sh "one-line summary"

The script sends the three server binaries and `pwa/dist` to the root updater.
Approve the resulting card on a phone with a pinned deploy key by sliding and
entering its PIN. `tunel-updated` keeps a copy of the running build, installs
the bundle, and restarts `tunel-cp` and then `tunneld`. The phone shows
"Checking the new build…". When a device reconnects running the new app, it
confirms the build without a tap, and the phone shows "Update installed.". If
no device does so within five minutes, the copy is restored. This route
deliberately cannot update `tunel-updated` itself or carry config files (see
the root components above).

### Root commands from a resident

A resident can ask to run one command as root with
`tunel-resident sudo -- <command> [args...]`. The command appears on the
phone as a card, and the operator approves it with the same slide and deploy
key PIN as a deploy. Nothing runs without that approval, and no password is
stored or sent. The command runs as a transient system unit, so it is not
confined by the updater's own sandbox.

Deploy in this order. First stage the phone bundle (as above), which carries
`tunneld`, `tunel-resident` and the app. Then run the updater install at the
desk, because `tunel-updated` is outside the bundle on purpose:

    sudo scripts/install-updater.sh

Until the second step, `tunel-resident sudo` answers that the updater does not
take root requests yet.

To take a deploy key's authority away at the desk, run
`sudo tunel-updated untrust <fingerprint>` with the full fingerprint (a prefix
is refused). See `docs/security.md`, "Root commands".

From a host terminal, the desk route installs the three daemon binaries, `tunel-sandbox`
with its AppArmor profile, and the PWA assets. It does not change provisioned
identity or state:

    cargo build --release -p tunneld -p tunel-cp -p tunel-sandbox
    npm --prefix pwa run build
    sudo scripts/update-deploy.sh
    systemctl --user restart tunel-cp   # user unit, in the operator's manager

`tunel-cp` runs as a **user** unit rather than a system one, because residents
are user units and a caller's own systemd manager already owns what it creates —
that is what keeps the launch and stop paths unprivileged.

An existing server needs one desk update (`scripts/update-deploy.sh`) before
its next phone deploy. A phone bundle never carries the sandbox, and
`scripts/tunel-stage.sh` refuses until it is installed.

The app records the build it is running in its header, taken from the service
worker's shell cache name. **That id is the only confirmation a deploy reached
the phone.** An installed PWA can go on serving a stale bundle after the server
has been updated, and nothing else on the device shows it: "I force-closed and
reopened it" is not observable, and what the *server* is serving — which
`md5sum` against `pwa/dist` will tell you — is a different question from what
*this phone* is running. Read the id off the header and compare it. Confusing a
fix that did not work with one that never arrived has cost hours.

### Approving a deploy from the phone

`install.sh` also provisions a second root daemon, `tunel-updated`
(`deploy/tunel-updated.service`), alongside `tunneld`. It has no config file —
every path is a CLI default or a flag `install.sh` sets (`--pwa-dir`, and
`--operator`, the account whose user manager runs `tunel-cp`) — and it owns three
Unix sockets: `stage.sock` (`0660 root:tunel-link`, reachable by the
operator's own account and therefore by residents, since building the
software is what a resident is for), `card.sock` (`0660 root:tunneld`,
reachable only by the `tunneld` service account, never by a resident) and
`admin.sock` (`0600`, root-only, for the desk commands below).

The flow, once a build is staged onto `stage.sock`:

1. `tunel-updated` quarantines the bundle, hashes it, and offers it to every
   enrolled phone as a `deploy_card` on the `update` channel.
2. The operator's device — after the one-time key ceremony below — taps to
   approve. The tap signs two things under two different keys: the outer
   `deploy_response` frame, under the device's ordinary session key; and,
   nested inside it, `deploy_sig`, over exactly the request id, the bundle's
   SHA-256 and a serial, under a second key generated for this purpose alone.
3. `tunel-updated` verifies both, replaces each binary and PWA file atomically,
   restarts `tunel-cp`, pushes a `deploy_result` while the phone's link is
   still alive, then restarts `tunneld`. The two restarts stay separate and in
   that order so the result can land before `tunneld` drops the link.

**The one-time key ceremony, done at the desk with the phone in hand.** The
masthead's key control (beside the build id) generates the phone's deploy
keypair, asks for a PIN twice — a key wrapped under a mistyped PIN can never
be recovered, only re-enrolled — and sends `deploy_enroll`. The updater
records a candidate and shows a fingerprint; `sudo tunel-updated trust
<fingerprint>` compares it against what the phone displays before pinning it.
**An empty set of pinned signers refuses every deploy by design** — enrolling
a key is not the same as trusting it.

The control-plane peer check is on by default when `cp_peer_check` is absent;
set `cp_peer_check = false` only to disable it explicitly. The current updater
guards a phone install with the automatic rollback watchdog described above.
An older installed updater may predate that watchdog; its deploy card says
"No automatic rollback on this server." On such a server, a partial install or
failed restart can require intervention at the machine, and the phone cannot
repair a tunnel it can no longer reach.

## Demo (three terminals)

    # config: tunneld.toml
    listen = "127.0.0.1:9443"
    unix_socket = "/tmp/tunel-demo/cp.sock"
    keys_path = "/tmp/tunel-demo/keys.json"
    registry_path = "/tmp/tunel-demo/registry.json"

    # config: cp.toml (see deploy/cp.toml.example for every field)
    registry_path = "/tmp/tunel-demo/registry-residents.json"
    store_dir = "/tmp/tunel-demo/traces"
    adapter_socket = "/tmp/tunel-demo/adapter.sock"
    tunnel_socket = "/tmp/tunel-demo/cp.sock"
    resident_bin = "/path/to/target/release/tunel-resident"

    # 1. daemon (binds the tunnel socket cp dials, so start it first)
    mkdir -p /tmp/tunel-demo
    target/release/tunneld run --config tunneld.toml

    # 2. control plane, then a resident working in some project directory.
    # --no-systemd runs the resident as a plain child process instead of a
    # systemd unit; drop it on a host where tunel-cp is installed as a service.
    target/release/tunel-cp --config cp.toml --no-systemd serve
    M=$(target/release/tunel-cp --config cp.toml --no-systemd start \
        --dir /path/to/project --mandate /path/to/project/agents/mandate.md)

    # 3. client: pair once, then watch and stop
    T=$(target/release/tunneld issue-token --config tunneld.toml)
    target/release/tunnel-cli pair --url ws://127.0.0.1:9443/ws --token "$T" --name laptop --state /tmp/tunel-demo/cli
    target/release/tunnel-cli tail --state /tmp/tunel-demo/cli --channel "trace/$M"
    target/release/tunnel-cli stop --state /tmp/tunel-demo/cli --model "$M"

The stop prints the cp's signed-and-attributed `stop_ack`, and it is a real
kill: `tunel-cp` freezes the resident's cgroup, SIGKILLs everything in it, and
confirms it is gone before acking. Kill `tunnel-cli tail`, let the resident
emit more frames, re-run `tail --after <last-seq>`: recent frames replay;
older evictions surface as a `replay_gap` message.
