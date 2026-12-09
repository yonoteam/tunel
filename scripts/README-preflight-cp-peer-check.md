# `preflight-cp-peer-check.sh` — ask before the deploy, not after

## What changed, and why this script exists

`tunneld` checks that whatever connects to its control-plane socket is running
under a named systemd unit, read through `SO_PEERCRED` from the connecting
pid's own cgroup. That check used to be **off unless a config file turned it
on**. It is now **on unless a config file turns it off**.

The reason for the flip is the deploy path, not the threat model. A deploy
bundle may carry binaries, static assets and `meta.json`, and never a config
file — deliberately, so a bundle can never rewrite a server's configuration.
A protection that had to be switched on by a line in `tunneld.toml` was
therefore a protection a server updated from the phone could never gain. A
default compiled into the daemon arrives with the daemon.

The cost of the flip is that a server starts enforcing it at the moment it
installs a new binary, with nobody having typed anything. If the answer is
wrong, every connection on `cp.sock` is refused: the control plane cannot
reach the tunnel, the phone loses the activity map, the kill switch and
everything else, and **no refusal shape exists on the wire that would say
why**. The daemon's log is the only account, and by then the operator is
reading it from a machine they may have to walk to.

So: run this first.

## Running it

```bash
scripts/preflight-cp-peer-check.sh                    # the default unit
scripts/preflight-cp-peer-check.sh some-other.service # a different one
```

No root, no writes, nothing started or stopped. It asks the operator's own
systemd for `tunel-cp.service`'s MainPID, reads that pid's cgroup, and
reproduces the daemon's matching rule against it.

| exit | means |
| --- | --- |
| 0 | the running control plane would be **accepted**. Nothing to write — leaving the key out of `tunneld.toml` is what asks for the default. |
| 1 | it would be **refused**. Do not deploy until this is fixed or `cp_peer_check = false` is written. |
| 2 | the question could not be answered — the control plane is not running, or its cgroup is unreadable from this account. **This is not a pass.** |

Three is separate from one on purpose. "I looked and the answer is no" and "I
could not look" lead to different actions, and a script that collapsed them
would report a stopped control plane as a configuration failure.

## The rule it reproduces

`cgroup_names_unit` in `crates/proto/src/cgroup.rs`, which `check_cp_peer` in
`crates/tunneld/src/cplink.rs` calls. The unit name must equal
a whole `/`-separated segment of a line of `/proc/<pid>/cgroup`, taken after
the last colon.

**Segment equality, never substring containment.** A unit named
`resident-tunel-cp.service-x.service` *contains* `tunel-cp.service` and is a
completely different unit; a `grep` would accept it and this does not. The
script's `awk` is written to fail that case. The Rust rule's tests in
`crates/tunneld/src/cplink/tests.rs` exercise it; the script's `awk` has no
test of its own.

**An empty unit is refused, not defaulted.** Every absolute cgroup path splits
to a leading empty segment, so an empty configured unit matches every peer —
the check would read as configured and enforce nothing. `PeerCheck`'s
`Deserialize` refuses `cp_peer_check = ""` at load with a message naming the
fix, `check_cp_peer` refuses it again at the call, and this script exits 2 on
it. The argument is read with `${1-...}` rather than `${1:-...}` precisely so
an explicitly empty argument reaches that guard instead of being quietly
replaced by the default.

## What a config file can say

There are two things to write, and no spelling for "on at the default" other
than saying nothing:

```toml
cp_peer_check = false                  # off
cp_peer_check = "some-other.service"   # require a different unit
```

`true` and `""` are both refused at load, each with a message naming the fix.
`true` names no unit and accepting it would mean guessing one.

**Write it at the top level, above the `[wg]` table header.** Below that
header TOML reads the key as `wg.cp_peer_check`, `deny_unknown_fields` refuses
the config, and the daemon does not start. The installers insert
`card_socket` and `preview_socket` above that header for the same reason.

## What this does not establish

The check raises the bar on who may speak on that socket; it does not close
it. Every resident runs under the operator's own uid, so a process running as
the operator can stop the control plane and start a unit of its own under the
same name, whose cgroup then satisfies this exactly. `check_cp_peer`'s own doc
comment states the residual. The dedicated resident host is the trust domain
(`docs/security.md`, *Trust boundary: the dedicated resident host*), and
nothing here changes that.
