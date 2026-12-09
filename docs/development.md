# Development

Server-side core of the thin tunnel (see `docs/` for the security notes).
Workspace: `proto` (shared protocol), `tunneld` (daemon), `tunel-cp`
(control plane: registry, trace store, stop path), `tunnel-cli` (test
client), `client-core` (client lib), `tunel-updated` (phone-approved root
updater), `tunel-wg-helper` (root WireGuard peer-removal helper), and
`tunel-sandbox` (the launcher that builds each resident's and app's write
boundary). `tunel-cp` also builds `tunel-resident`, the shim each resident
runs under.

Plus `pwa/` — the browser PWA `tunneld` serves to the phone (TypeScript, no
framework; vendored Noise/crypto; built with `esbuild`). It's a separate npm
workspace, not part of the Cargo workspace.

## Build and test

The supported JavaScript runtime is Node.js 22.19 or newer. CI pins the Rust
toolchain, with the `rustfmt` and `clippy` components, in
`.github/workflows/quality.yml`. On a clean clone, install the CI-equivalent
one-time prerequisites before running the gate:

    rustup component add rustfmt clippy
    npm --prefix pwa ci
    npm --prefix pwa run install:browser  # locked Playwright 1.65.1: chromium-headless-shell, webkit
    sudo npm --prefix pwa run install:browser:ci  # webkit's system libraries (root; not needed by the other browser)
    cargo install cargo-audit --version 0.22.2 --locked
    cargo install cargo-nextest --locked

Run the canonical quality gate before making a full-quality claim, a merge
to `main`, or a deploy:

    make check-everything

It executes every static, Rust, local-dictation, PWA, real-browser, and
dependency-advisory gate, with the PWA **walkthrough** prerequisites mandatory
rather than silently skipped,
and prints a final manifest naming each gate, its result and its wall time.
Rust tests run under `cargo-nextest` (`cargo install cargo-nextest --locked`),
which the gate requires. A successful `make check-everything` is the
repository's full quality claim. The gate also needs the tools
`CONTRIBUTING.md` lists beyond these: `minisign`, `socat`, `python3` and the
`tunel` micromamba environment. `scripts/preflight.sh` names any that are
missing, with the command that installs it.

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

The Rust advisory command requires zero vulnerabilities and zero advisory
warnings, including unmaintained, unsound and yanked packages. There are no
ignored advisories or accepted exceptions. See
[Dependency advisories](security.md#dependency-advisories) for the current policy
and Web Push migration history.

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

    mkdir -p tmp
    DRY_RUN=1 PREFIX="$(mktemp -d "$PWD/tmp/asr-preview.XXXXXX")" ./scripts/install-asr.sh
    ./scripts/install-asr.sh

The dry-run command only renders a preview beneath its caller-supplied prefix.
The real command creates or updates the pinned `tunel` micromamba environment,
downloads only the locked Distil-Whisper snapshot files, verifies their hashes,
and installs/restarts the operator's user unit. It reads the existing control
plane `store_dir` from `/etc/tunel/cp.toml` unless `TUNEL_CP_CONFIG` names a
different config. This model, Python environment, and service are deliberately
outside the phone-approved deploy bundle; installing them is never a phone
side effect. See `asr/THIRD_PARTY.md` for provenance and licenses.

## Demo (three terminals)

    # identity: CA, TLS, WireGuard and VAPID files for the demo
    target/release/tunneld provision --host 127.0.0.1 --out-dir /path/to/tunel/tmp/tunel-demo

    # config: tunneld.toml (start from deploy/tunneld.toml.example: every key
    # in it without a default is required, including the [wg] table; point the
    # vapid, CA and TLS paths at the files provision wrote)
    listen = "127.0.0.1:9443"
    unix_socket = "/path/to/tunel/tmp/tunel-demo/cp.sock"
    keys_path = "/path/to/tunel/tmp/tunel-demo/keys.json"
    registry_path = "/path/to/tunel/tmp/tunel-demo/registry.json"

    # config: cp.toml (see deploy/cp.toml.example for every field)
    registry_path = "/path/to/tunel/tmp/tunel-demo/registry-residents.json"
    store_dir = "/path/to/tunel/tmp/tunel-demo/traces"
    adapter_socket = "/path/to/tunel/tmp/tunel-demo/adapter.sock"
    tunnel_socket = "/path/to/tunel/tmp/tunel-demo/cp.sock"
    resident_bin = "/path/to/target/release/tunel-resident"

    # 1. daemon (binds the tunnel socket cp dials, so start it first)
    mkdir -p /path/to/tunel/tmp/tunel-demo
    target/release/tunneld run --config tunneld.toml

    # 2. control plane, then a resident working in some project directory.
    # --no-systemd runs the resident as a plain child process instead of a
    # systemd unit; drop it on a host where tunel-cp is installed as a service.
    target/release/tunel-cp --config cp.toml --no-systemd serve
    M=$(target/release/tunel-cp --config cp.toml --no-systemd start \
        --dir /path/to/project --mandate /path/to/project/mandate.md)

    # 3. client: pair once, then watch and stop
    T=$(target/release/tunneld issue-token --config tunneld.toml)
    P=$(jq -r .noise_pub /path/to/tunel/tmp/tunel-demo/keys.json | base64 -d | od -An -tx1 | tr -d ' \n')   # keys.json (written at first start) holds base64; pair takes hex
    target/release/tunnel-cli pair --url ws://127.0.0.1:9443/ws --token "$T" --server-pub "$P" --name laptop --state /path/to/tunel/tmp/tunel-demo/cli
    target/release/tunnel-cli tail --state /path/to/tunel/tmp/tunel-demo/cli --channel "trace/$M"
    target/release/tunnel-cli stop --state /path/to/tunel/tmp/tunel-demo/cli --model "$M"

The stop prints the cp's signed-and-attributed `stop_ack`, and it is a real
kill. Without `--no-systemd`, `tunel-cp` freezes the resident's cgroup,
SIGKILLs everything in it, and confirms it is gone before acking. Kill
`tunnel-cli tail`, let the resident emit more frames, re-run
`tail --after <last-seq>`: recent frames replay; older evictions surface as a
`replay_gap` message.
