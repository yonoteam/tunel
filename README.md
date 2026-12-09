# Tunel

Tunel connects AI agents running on your own Ubuntu server to your phone.
These agents are residents. Read their full conversations and tool output,
send messages, answer approvals and stop a resident from the phone.

The Home Screen app also lets you launch residents, browse their files and
approve software updates. The connection runs through your own encrypted
WireGuard tunnel.

![Tunel Home Screen app showing a running resident](docs/images/tunel-home.png)

## What it trusts

Use a dedicated server. Residents share the account that runs Tunel and are
trusted with that server. Your phone and personal computer are the protected
side. Keep the personal computer's firewall set to refuse new connections
from the resident server. Only `51820/udp` needs to be public.
Read the [security model](docs/security.md) before enrolling a device.

## Requirements

- Ubuntu 24.04 on x86_64, booted with systemd and AppArmor enabled.
- A public address without CGNAT, with a router port forward for `51820/udp`
  to this computer if needed.
- Claude Code or Codex installed and signed in for the account that will run
  Tunel, with `claude` or `codex` on that account's `PATH`.
- A phone or tablet with WireGuard and a browser that can install a Home
  Screen web app. The setup guide covers iPhone and iPad.

## Install

Run this as your own account, without `sudo`:

```bash
curl -fsSL https://github.com/yonoteam/tunel/releases/latest/download/get-tunel.sh | bash
```

It asks for your public host and UDP port, a folder to browse and launch in,
and whether to set up dynamic DNS. An empty folder leaves launching from the
phone off. It installs the required packages, verifies the signed release
and calls `sudo` for installation.

For unattended setup, put the answers in the environment of `bash`:

```bash
curl -fsSL https://github.com/yonoteam/tunel/releases/latest/download/get-tunel.sh |
  TUNEL_WG_ENDPOINT=vpn.example.com:51820 \
  TUNEL_BROWSE_ROOT=/home/you/work \
  TUNEL_DYNDNS=0 TUNEL_SKIP_ADD_DEVICE=1 \
  bash -s -- --yes
```

`TUNEL_WG_ENDPOINT` is required only on a first install. `TUNEL_BROWSE_ROOT`
may be empty. `TUNEL_DYNDNS` is `0` or `1` and defaults to `0`.
`TUNEL_SKIP_ADD_DEVICE=1` skips phone setup. Without an open terminal,
`--yes` also skips that step and prints the command to run later.

Optional variables are `TUNEL_VERSION` for a release tag such as `v0.1.0`
(default latest), `TUNEL_RELEASE_URL` for an asset base URL or `file://`
directory, `TUNEL_WG_ADDR` (default `10.7.0.1`) and `PREFIX` (default
`/etc/tunel`). Set them on `bash` in the same way. An update asks no setup
questions and keeps the existing configuration.

To download and verify before running, install `curl` and `minisign`, then
fetch these files from one release. This example pins `v0.1.0`:

```bash
mkdir tunel-download
cd tunel-download
release_url=https://github.com/yonoteam/tunel/releases/download/v0.1.0
curl -fsSL "$release_url/get-tunel.sh" -o get-tunel.sh
curl -fsSL "$release_url/SHA256SUMS" -o SHA256SUMS
curl -fsSL "$release_url/SHA256SUMS.minisig" -o SHA256SUMS.minisig
curl -fsSL "$release_url/tunel-v0.1.0-x86_64-linux.tar.gz" -o tunel-v0.1.0-x86_64-linux.tar.gz
minisign -Vm SHA256SUMS -P RWQ4CGCFe4t1LRnToFV8itUelIlP1sKE3CkNo5WX9ZHXZCEARK5681Hm
sha256sum -c --ignore-missing SHA256SUMS
TUNEL_RELEASE_URL="$release_url" bash get-tunel.sh
```

Run each verification successfully before running the script. The public key
is `RWQ4CGCFe4t1LRnToFV8itUelIlP1sKE3CkNo5WX9ZHXZCEARK5681Hm`.
The script downloads and verifies that same release before unpacking it.

When asking interactively for an endpoint with no host supplied, the installer
makes one request to `https://api.ipify.org` to offer your public address as
the default. It does not make that address lookup under `--yes`.
Release downloads and an optional dynamic DNS updater also use the network.

After a first install, if setup says to restart, restart this computer before
launching a resident from your phone. Logging out is not enough to refresh
the running user manager's groups.

## Add a phone

The installer offers guided setup. To add another device later, run:

```bash
sudo tunneld add-device --config /etc/tunel/tunneld.toml
```

It guides you through WireGuard, trusting the certificate, adding the Home
Screen app and pairing. Open Tunel from the Home Screen. Enrol a deploy key
with a PIN to approve updates, and compare its fingerprint at the terminal.
See the [complete phone instructions](docs/operations.md#install-tunel-on-an-iphone-or-ipad),
including recovery and setting up a deploy key later.

## Update

Run the same install command again. It keeps your settings, server identity
and device pairings. Change settings in `/etc/tunel/cp.toml` and
`/etc/tunel/tunneld.toml`. See [operations](docs/operations.md#updating-an-existing-install)
for source builds and phone-approved deploys.

## Uninstall

```bash
sudo /usr/local/share/tunel/scripts/uninstall.sh
```

This stops residents and removes the programs and services. It keeps the
server identity and installer. To remove those too, run:

```bash
sudo /usr/local/share/tunel/scripts/uninstall.sh --purge
```

The `tunneld` service account, the `tunel-link` group and the operator
account's linger setting remain.

## On a Mac

Run Tunel inside an Ubuntu 24.04 x86_64 VM with systemd and AppArmor.
Make the VM's WireGuard UDP port reachable from your phone.

See [development](docs/development.md) for builds and tests,
[operations](docs/operations.md) for server and phone details, and
[contributing](CONTRIBUTING.md) to send a change.
