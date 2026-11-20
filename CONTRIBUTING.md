# Contributing

## Check out the code at a short path

The browser walkthrough and the device tests start servers that bind Unix
sockets under the checkout's `tmp/` directory. A Unix socket path may be at
most 107 bytes. If the checkout's root path is longer than 34 bytes, those
paths exceed the limit and the tests fail to bind (measured 2026-11-15). Clone
into a short path such as `~/tunel`, or use a git worktree of such a clone.

## What you need

- Rust with rustfmt and clippy. CI uses the tested toolchain 1.97.1.
- `cargo-nextest`, which runs the Rust tests:

      cargo install --locked cargo-nextest --version 0.9.148

- `cargo-audit`, which checks the Rust dependencies for advisories:

      cargo install cargo-audit --version 0.22.2 --locked

- Node 22.19 or newer, with npm 11.20.0. CI uses Node 26.12.0, which bundles
  that npm version, to match the toolchain used to validate the lockfile.
  CI also denies Rust compiler warnings and rejects dependency advisories at
  every severity; npm install-script approval is limited to reviewed versions.
- A C toolchain and perl.
- `minisign`, for release signature tests: `sudo apt-get install minisign`.
- `socat` and `python3`, for deploy staging tests: `sudo apt-get install socat python3`.
- `micromamba`, with an environment named `tunel`. Create it with:

      micromamba create -y -n tunel python=3.14.6 pip=26.1.2

On Ubuntu 24.04 the tests that start a real sandbox need the
system-wide AppArmor restriction turned off for the session, because the
test build of `tunel-sandbox` has no profile:

    sudo sysctl -w kernel.apparmor_restrict_unprivileged_userns=0

The setting returns to its default at every reboot, so run it again after one.
A product install does not need it. The installer loads a profile for the
installed sandbox instead. Those tests fail with a message that names this
command when the setting is still on.

Run `scripts/preflight.sh cargo-test` first to check Rust test prerequisites.
A full gate checks the prerequisites of every selected gate automatically and
prints the command to fix each gap.

## Running the checks

Every build and test goes through `scripts/run.sh`, which allows one run at a
time per checkout, caps memory and saves a log. The two gate targets already
run through it:

    make check-affected      # only the gates your changes can affect
    make check-everything    # every gate, before you send a change

A new or changed test should pass several runs under load:

    scripts/run.sh --load 3 -- <the test command>

Tests must not wait for a fixed time. Wait for a signal the code emits, or use
the helpers the tests already provide.

## Sending a change

Keep a change small and focused, and say in the description what a person can
now do or see. Report security problems as described in `SECURITY.md`, not in a
public issue.
