# Operations

## Install on a server + install Tunel on an iPhone or iPad

A source deployment installs CA/TLS/WireGuard/VAPID material and the systemd
units in two phases. Dynamic DNS is optional on a first install with `DYNDNS=1`. Build unprivileged, then install as root with the
prebuilt artifacts: `install.sh` refuses to build as root, because `cargo build`
and `npm ci` execute every dependency's build scripts. The server needs
systemd 254 or later.

    cargo build --release -p tunneld -p tunel-cp -p tunel-updated -p tunel-wg-helper -p tunel-sandbox
    npm --prefix pwa ci && npm --prefix pwa run build

    sudo TUNNELD_BIN=$PWD/target/release/tunneld SKIP_PWA_BUILD=1 \
         PREFIX=/etc/tunel WG_ENDPOINT=<your-dyndns-host>:51820 \
         BROWSE_ROOT=/home/you/Programs \
         ./install.sh

`WG_ENDPOINT` is required on a first install: it is what the phone's WireGuard client dials from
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

Every other variable is documented in the `Environment variables:` block at
the top of `install.sh`. `DRY_RUN=1` needs both a scratch `PREFIX` and an
explicit scratch `SHARE_DIR` to render the files without touching the system.

For ordinary phone controls, **enrolment is the only per-device capability
boundary**: any enrolled phone may launch, browse, chat, stop, remove a session,
choose which sessions notify it, answer a resident's approval requests, read
any file inside any resident's working directory, and save edits to an
existing text file there. Approving a software deploy has one additional
boundary: the phone must hold a separate deploy key whose fingerprint an
operator has pinned at the desk. Removal cannot be undone — it deletes the
session's record and transcript, and never touches the working directory or
anything in it. Enrol a device you would hand the machine to.

The installer then prints the steps it cannot do for you: the router
port-forward, and adding each phone or tablet with `sudo tunneld add-device`.

### Dynamic DNS

A first install adds the updater only if you choose it or set `DYNDNS=1`.
An update never adds, changes or removes its timer. To enable it later on a
default install, copy the installed release templates and render their prefix:

```bash
sudo install -m 755 /usr/local/share/tunel/deploy/dyndns-update.sh /etc/tunel/dyndns-update.sh
sudo install -m 644 /usr/local/share/tunel/deploy/dyndns-update.service /etc/systemd/system/dyndns-update.service
sudo sed -i 's#__PREFIX__#/etc/tunel#g' /etc/systemd/system/dyndns-update.service
sudo install -m 644 /usr/local/share/tunel/deploy/dyndns-update.timer /etc/systemd/system/dyndns-update.timer
sudo touch /etc/tunel/dyndns-update.env
sudo chmod 600 /etc/tunel/dyndns-update.env
sudoedit /etc/tunel/dyndns-update.env
```

The `touch` command preserves an existing provider file. Keep its settings and
fill in `DYNDNS_HOST` and `DYNDNS_TOKEN` for your provider. The default API is
DuckDNS. Set `DYNDNS_URL_TEMPLATE` if your provider needs another URL, with
`__HOST__` and `__TOKEN__` placeholders. If you installed under another
`PREFIX`, use it in place of `/etc/tunel`, including the service substitution.
Then enable the timer:

```bash
sudo systemctl daemon-reload
sudo systemctl enable --now dyndns-update.timer
```

### The two root components: the updater and the device-removal helper

Two parts of Tunel run as root and are installed only from a terminal on the
server, never by a phone deploy. This is deliberate: a phone deploy cannot
replace the programs that check it, so a bad build cannot ship itself.

- **`tunel-updated`** installs phone-approved deploys and rolls one back if no
  device reconnects to it. `install.sh` installs it.
- **`tunel-wg-helper`** lets a phone remove a device completely, including its
  WireGuard entry. `install.sh` installs it too. If that step fails, the
  install still completes, and the installer prints the command to retry:
  `sudo /usr/local/share/tunel/scripts/install-wg-helper.sh`. Without the helper, removing a device
  from a phone answers that the helper is unavailable, and nothing is removed.

After pulling a new version of Tunel, a phone deploy updates everything else.
These two are updated from the server's terminal, after building. Run this
from the updated checkout to install the binaries just built there:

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

Coordinator launches require a harness the server recognises. Before
creating the requested directory or registering a resident, the server runs
the harness binary with `--version` and refuses the launch unless the answer
names Codex or Claude Code. A resident given the coordinator capability can
discover and contact other residents through the coordinator tools. A write-grant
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
- A text file opens in an editor. Leaving the file saves it, and the server
  writes it only if it still has the bytes the phone loaded: a file a resident
  changed in the meantime is left alone, and the app offers to compare the two
  versions, keep yours or use the one on disk. Only an existing regular file
  that the operator's account can write is saved, and the server never creates
  one.
- A file larger than `EDIT_MAX_BYTES` (`crates/proto/src/write.rs`) opens
  read-only in the reader with "This file is too large to edit." The reader
  fetches only the window on screen, and above `RAIL_ABOVE_BYTES`
  (`pwa/src/views/reader-limits.ts`) a rail down the side moves through the
  file.
- Long listings are cut at `MAX_LISTING_ENTRIES` names
  (`crates/tunel-cp/src/read.rs`) and say how many were left out. A file that
  is not text is named but not opened, decided by what is in it rather than by
  its extension.
- Nothing in the explorer renames, deletes or creates a file. The only thing
  the app can create in a resident's tree is the directory a launch makes.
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

### History length and resident limits

Four `cp.toml` keys have defaults and appear commented out in
`deploy/cp.toml.example`. Uncomment one in `PREFIX/cp.toml` to change it, then
restart `tunel-cp` (`systemctl --user restart tunel-cp`).

- `trace_cap_bytes` (default 64 MiB) is the most bytes one resident's trace
  keeps on disk. Past it the oldest records are dropped, so this sets how far
  back the phone can scroll. A larger value costs `tunel-cp` memory when a
  history request scans the file. The reasoning behind the default is at
  `DEFAULT_TRACE_CAP_BYTES` in `crates/tunel-cp/src/store.rs`.
- `memory_max` (default `"8G"`, in systemd's syntax) is each resident's hard
  memory wall. Past it the kernel stops the resident, and the phone shows
  "Stopped at its memory limit." Raise it if ordinary work, such as a release
  build, reaches it.
- `tasks_max` (default 4096) caps a resident's processes and threads.
- `cpu_weight` (default 50) is a relative CPU share, not a cap. It divides CPU
  time between residents and `tunel-cp` when the machine is busy.

The three resident limits apply to residents launched after the restart. A
running resident keeps the limits it started with.

### Logs and diagnostics recordings

`tunel-cp` writes its log to its user unit's journal
(`journalctl --user -u tunel-cp`). `RUST_LOG` sets the filter, in `tracing`
directive syntax such as `info,tunel_cp=debug`. Unset or unparsable, the filter
is `info`. To set it, run `systemctl --user edit tunel-cp`, add
`Environment=RUST_LOG=info,tunel_cp=debug` under `[Service]`, and restart the
unit. `tunneld` does not read `RUST_LOG` and logs at `info`.

When `tunel-cp` loads `cp.toml`, it logs a warning for each top-level key it
does not read. Such a key is usually a misspelling, and the setting it was
meant to change is not in effect.

The Settings switch "Record diagnostics" sends a record of what the app showed
and of the text typed into it to the server, which stores it as JSON lines in a
`diagnostics` directory beside `store_dir` (`PREFIX/state-cp/diagnostics` on a
default install). Each file holds one segment of one device's recording.
`Caps::SHIPPED` in `crates/tunel-cp/src/diagnostics.rs` bounds the size of a
file, the directory's total size and its file count. Past those, the server
deletes the oldest recordings. Residents can read the directory. See
[security.md](security.md), "Phone diagnostics".

### Updating an existing install

#### One-time upgrade for write grants across resident restarts

**Install the reader before the writer.** This applies to existing servers
moving from a build without grant links. The reader understands and preserves
a grant's optional `predecessor_id` but never creates one. The writer can add
it to `write-grants.json` after a resident restarts. Earlier control planes
reject that field at startup. Automatic rollback restores binaries but leaves
the grant store in place.

1. Obtain both builds and their control-plane checksums. The reader source has
   `CREATE_GRANT_LINKS` set to `false` in `crates/tunel-cp/src/grant.rs`.
   If the reader is unavailable, postpone the upgrade.
2. Finish pending grants and stop all residents except any resident needed to
   stage the update. Do not approve grants during the migration. Install the
   reader. For a phone deployment, verify **Installed** for its request and
   serial after reconnecting. A restart or a pending confirmation is insufficient.
3. Match both the installed and running `tunel-cp` against the reader checksum.
   The app build ID can be identical across the two releases. Stop on any
   mismatch, timeout or rollback. Leave the confirmed reader in place until
   the next step.
4. Check the stopped residents and reader bytes again. Install the writer as
   a separate update and repeat the confirmation and checksum checks against
   the writer. Only then resume residents and request fresh grants.

This order is enforced manually. Skipping the reader can leave the watchdog
with an incompatible rollback build. Once links exist, never downgrade below
the reader. If an incompatible binary cannot start, reinstall a verified
reader or newer build from the desk, preserving the complete grant store.
Stopping residents does not remove existing links.

#### Server update

Run the [installation command](../README.md#install) again to update an installed
server. It keeps settings and device pairings and replaces the installed release,
including the updater, device-removal helper, sandbox, app and unit files.

`install.sh` chooses update mode when `PREFIX` contains `vapid_pub.txt`,
`tunneld.toml`, `cp.toml` and the `state-cp` directory, with `REPROVISION` unset.
It keeps both configs and the server identity, adding missing supported config
keys. Change settings in `PREFIX/cp.toml` and `PREFIX/tunneld.toml`.
Update mode needs none of `WG_ENDPOINT`, `HOST`, `WG_ADDR`, `BROWSE_ROOT`,
`DYNDNS`, `CLAUDE_BIN` or `CODEX_BIN` and ignores them if set.
The account must stay the owner of `PREFIX/state-cp`.

A first install which stopped after those files and `state-cp` existed is
finished by an update, which never adds the dynamic DNS timer. Enable it as
[the dynamic DNS section](#dynamic-dns) shows.

A partial prefix without all of those files resumes a first install and keeps
any identity already created. `REPROVISION=1` selects first-install mode.

The following paths update a code change built from a checkout.

From a resident, or from an unprivileged operator shell, build and stage the
fixed phone bundle:

    cargo build --release -p tunneld -p tunel-cp -p tunel-sandbox
    npm --prefix pwa run build
    scripts/tunel-stage.sh "one-line summary"

The script sends the three server binaries and `pwa/dist` to the root updater.
Approve the resulting card on a phone with a pinned deploy key by sliding and
entering its PIN. `tunel-updated` keeps a copy of the running build, installs
the bundle, and restarts `tunel-cp` and then `tunneld`. The phone shows
"Checking the new version…". When a device reconnects running the new app, it
confirms the build without a tap, and the phone shows "Deploy installed.". If
no device does so within `COMMIT_WINDOW` (`crates/tunel-updated/src/watchdog.rs`),
the copy is restored. This route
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
`tunneld`, `tunel-cp`, `tunel-resident` and the app. Then run the updater
install at the desk, because `tunel-updated` is outside the bundle on purpose:

    cargo build --release -p tunel-updated
    sudo scripts/install-updater.sh

Until the second step, `tunel-resident sudo` answers that the updater does not
take root requests yet.

To take a deploy key's authority away at the desk, run
`sudo tunel-updated untrust <fingerprint>` with the full fingerprint (a prefix
is refused). See [security.md](security.md), "Root commands".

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

The desk update also installs `/etc/tmpfiles.d/tunel-sandbox-<operator uid>.conf`
and checks the candidate CP's `check-private-tmp` command as the operator before
any daemon restart. A failed check restores the previous rule together with the
sandbox binary/profile. Phone staging performs the same prerequisite check;
install the desk update before staging a CP that requires it. Ordinary uninstall
removes the rule after resident, app and CP units stop, preserving server identity.

Private temporary directories use the host's `/tmp` filesystem and survive CP
restarts and age-based cleanup while their unit may still be running. If an
administrator mounts `/tmp` as tmpfs, temporary bytes therefore count against
memory. A reboot recreates backing on demand. Explicit administrator removal is
outside this lifetime guarantee. A local account can deny a launch by
pre-creating its predictable `/tmp/tunel-sandbox-<uid>-<store hash>` root; CP
refuses unsafe roots without repairing or following them. Rolling back to an
older CP may leave new-layout backing until a later new CP or boot.

An existing server needs one desk update (`scripts/update-deploy.sh`) before
its next phone deploy. A phone bundle never carries the sandbox, and
`scripts/tunel-stage.sh` refuses while the installed sandbox is missing or
answers a different interface version from the one the build expects.

The app shows the build it is running in Settings, in the Build row under
About. The id is the service worker's shell cache name. **That id is the only
confirmation a deploy reached the phone.** An installed PWA can go on serving a stale bundle after the server
has been updated, and nothing else on the device shows it: "I force-closed and
reopened it" is not observable, and what the *server* is serving — which
`md5sum` against `pwa/dist` will tell you — is a different question from what
*this phone* is running. Read the id in Settings and compare it. Confusing a
fix that did not work with one that never arrived has cost hours.

### Approving a deploy from the phone

Check the [write-grant upgrade order](#one-time-upgrade-for-write-grants-across-resident-restarts)
before moving an existing server to a build that writes grant links.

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
2. The operator's device — after the one-time key ceremony below — approves
   with a slide and the deploy key's PIN. The approval signs two things under
   two different keys: the outer `deploy_response` frame, under the device's
   ordinary session key; and, nested inside it, `deploy_sig`, over exactly the
   request id, the bundle's SHA-256 and a serial, under a second key generated
   for this purpose alone.
3. `tunel-updated` verifies both, replaces each binary and PWA file atomically,
   restarts `tunel-cp`, pushes a `deploy_result` while the phone's link is
   still alive, then restarts `tunneld`. The two restarts stay separate and in
   that order so the result can land before `tunneld` drops the link.

**The one-time key ceremony, done at the desk with the phone in hand.** The
Set up deploy key control in Settings, under Deploy key, generates the
phone's deploy keypair, asks for a PIN twice — a key wrapped under a mistyped
PIN can never be recovered, only re-enrolled — and sends `deploy_enroll`. The updater
records a candidate and shows a fingerprint; `sudo tunel-updated trust
<fingerprint>` compares it against what the phone displays before pinning it.
**An empty set of pinned signers refuses every deploy by design** — enrolling
a key is not the same as trusting it.

The control-plane peer check is on by default when `cp_peer_check` is absent;
set `cp_peer_check = false` only to disable it explicitly. The current updater
guards a phone install with the automatic rollback watchdog described above.
An older installed updater may predate that watchdog; the current app's deploy
card then says "Restarts Tunel. No automatic rollback on this computer."
Updating the app does not add a watchdog to the installed updater; that needs
the separate `scripts/install-updater.sh` desk install. On such a server, a
partial install or failed restart can require intervention at the machine,
and the phone cannot repair a tunnel it can no longer reach.
