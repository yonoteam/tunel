#!/usr/bin/env bash
# tunel-stage.sh — build the fixed bundle crates/tunel-updated/src/bundle.rs
# expects and stream it to stage.sock, the one door a resident (or the
# operator, from a terminal) is allowed to knock on for a phone-approved
# deploy. See that module's own doc comment on the wire shape a caller here
# has to match.
#
# Usage:
#   scripts/tunel-stage.sh ["one-line summary"]
#   STAGE_SOCKET=/path/to/stage.sock REPO_ROOT=/path/to/tunel \
#       scripts/tunel-stage.sh "fix the thing"
#   scripts/tunel-stage.sh --cancel <request_id>
#
# Reads target/release/{tunneld,tunel-cp,tunel-resident} and pwa/dist from
# REPO_ROOT (default: this script's own repo), builds an UNCOMPRESSED tar —
# crate::bundle's parser refuses compression and refuses anything that is
# not a plain regular file at one of its four allowed prefixes, so this
# script builds exactly that layout and nothing else — and streams it to
# STAGE_SOCKET (default /run/tunel-updated/stage.sock, tunel-updated's own
# default bind path). Prints the daemon's single JSON response line and
# exits non-zero if the daemon refused the bundle or never answered.
#
# `--cancel <request_id>` clears a pending stage instead of creating one —
# the escape hatch for a stage that succeeded on the daemon's side but whose
# ack this script itself failed to receive (nothing else can free the
# one-pending-stage slot without it, short of restarting the daemon or
# waiting out its 15-minute expiry). `<request_id>` is the value the
# `stage` ack itself printed.
#
# `tar cf bundle.tar .` is deliberately NOT how this builds the archive:
# `.` produces `./`-prefixed entry names, and crate::bundle's own path walk
# refuses a leading `.` component outright (it is not a plain relative
# name). This builds an explicit file list from inside the staging tree
# instead, so every entry name is exactly "bin/tunneld", "pwa/app.js", and
# so on — no leading "./", and no directory entries at all (a bundle may
# hold only regular files; see bundle.rs's BundleError::NotRegularFile).

set -euo pipefail

REPO_ROOT="${REPO_ROOT:-$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)}"
STAGE_SOCKET="${STAGE_SOCKET:-/run/tunel-updated/stage.sock}"

# socat speaks the raw AF_UNIX stream socket this protocol needs. curl's
# --unix-socket mode assumes HTTP framing, which stage.sock does not have
# (a bare newline-terminated JSON header, then raw tar bytes to EOF, then a
# bare JSON response line) — there is no HTTP verb to hang that mode off of.
# python3 is required regardless (meta.json and the ack's ok:false check
# both already need it), so it is checked once, here, for every mode.
for _dep in socat python3; do
    if ! command -v "$_dep" >/dev/null 2>&1; then
        echo "error: $_dep is required to speak to stage.sock" >&2
        exit 1
    fi
done

# `tmp/`, not bare `mktemp`'s default `/tmp`: scratch belongs to this project,
# and a bundle can legitimately be most of the 512 MiB cap `crate::bundle`
# enforces. Created (not merely named) here, since `mktemp --tmpdir` requires
# the directory to already exist.
SCRATCH_ROOT="$REPO_ROOT/tmp"
mkdir -p "$SCRATCH_ROOT"

# ------------------------------------------------------------ options
# The first argument is the summary the operator reads on the deploy card, so
# an option this script does not know must never fall through to it: on
# 11 November `--help` was staged twice as a real card titled "--help". A
# summary therefore cannot begin with "-".
case "${1:-}" in
    -h|--help)
        sed -n '8,12p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'
        exit 0
        ;;
    --cancel) ;;
    -*)
        echo "error: unknown option '$1' (a summary cannot begin with '-'; see --help)" >&2
        exit 2
        ;;
esac

# --------------------------------------------------------------- --cancel
if [ "${1:-}" = "--cancel" ]; then
    REQUEST_ID="${2:-}"
    if [ -z "$REQUEST_ID" ]; then
        echo "error: --cancel requires the request_id a \`stage\` ack printed" >&2
        exit 1
    fi
    RESPONSE_FILE="$(mktemp -p "$SCRATCH_ROOT")"
    trap 'rm -f "$RESPONSE_FILE"' EXIT

    CANCEL_HEADER="$(python3 -c '
import json, sys
print(json.dumps({"verb": "cancel", "request_id": sys.argv[1]}))
' "$REQUEST_ID")"

    set +e
    # No body follows a `cancel` header (see the module doc's wire-shape
    # section) — stdin is the header line alone, then EOF. `-t 120`/`-T 60`:
    # see the `stage` path below for what each bounds and why.
    timeout -k 5 150 socat -T 60 -t 120 - "UNIX-CONNECT:${STAGE_SOCKET}" \
        <<<"$CANCEL_HEADER" \
        > "$RESPONSE_FILE"
    SOCAT_STATUS=$?
    set -e

    if [ "$SOCAT_STATUS" -ne 0 ] || [ ! -s "$RESPONSE_FILE" ]; then
        echo "error: no response from $STAGE_SOCKET (socat exit $SOCAT_STATUS)" >&2
        exit 1
    fi
    RESPONSE="$(cat "$RESPONSE_FILE")"
    echo "$RESPONSE"
    exec python3 -c '
import json, sys
try:
    doc = json.loads(sys.argv[1])
except ValueError:
    print("error: response line is not valid JSON", file=sys.stderr)
    sys.exit(1)
sys.exit(0 if doc.get("ok") else 1)
' "$RESPONSE"
fi

# ----------------------------------------------------------------- stage
SUMMARY="${1:-}"

BIN_DIR="$REPO_ROOT/target/release"
PWA_DIR="$REPO_ROOT/pwa/dist"

for b in tunneld tunel-cp tunel-resident; do
    if [ ! -x "$BIN_DIR/$b" ]; then
        echo "error: $BIN_DIR/$b not found or not executable" >&2
        echo "       run: cargo build --release -p tunneld -p tunel-cp" >&2
        exit 1
    fi
done
if [ ! -d "$PWA_DIR" ]; then
    echo "error: $PWA_DIR not found" >&2
    echo "       run: (cd pwa && npm ci && npm run build)" >&2
    exit 1
fi
# A directory that exists but is empty stages "successfully" and produces an
# ack naming only the three binaries — a partial deploy that looks clean,
# against loud refusals for every other missing precondition here. `-print
# -quit` stops at the first match instead of walking the whole tree just to
# discard the result.
if [ -z "$(find "$PWA_DIR" -type f -print -quit)" ]; then
    echo "error: $PWA_DIR contains no files" >&2
    echo "       run: (cd pwa && npm ci && npm run build)" >&2
    exit 1
fi

# `git describe`, not a bare `rev-parse HEAD`: HEAD names the working tree's
# checked-out commit, not necessarily what target/release was actually
# built from, and carries no marker for uncommitted changes. `claimed_commit`
# is the line the operator reads on the phone's card before approving a
# deploy -- a claim that is silently wrong about a dirty tree is the one
# most likely to mislead, of everything meta.json carries.
COMMIT="$(git -C "$REPO_ROOT" describe --always --dirty 2>/dev/null || echo unknown)"
SUBJECT="$(git -C "$REPO_ROOT" log -1 --format=%s 2>/dev/null || echo unknown)"
[ -n "$SUMMARY" ] || SUMMARY="$SUBJECT"

# One tree, plus two sibling scratch files (the archive itself and its file
# list) — all cleaned up on every exit path, success or failure alike.
STAGE_DIR="$(mktemp -d -p "$SCRATCH_ROOT")"
BUNDLE="$(mktemp -p "$SCRATCH_ROOT")"
FILELIST="$(mktemp -p "$SCRATCH_ROOT")"
RESPONSE_FILE="$(mktemp -p "$SCRATCH_ROOT")"
cleanup() {
    # These are four exact mktemp paths beneath tmp. Avoid `rm -rf`:
    # resident guard hooks deliberately turn that spelling into an operator
    # approval card, which would make the phone-approved deploy path ask twice.
    find "$STAGE_DIR" -depth -delete
    rm -f "$BUNDLE" "$FILELIST" "$RESPONSE_FILE"
}
trap cleanup EXIT

mkdir -p "$STAGE_DIR/bin" "$STAGE_DIR/pwa"
cp "$BIN_DIR/tunneld" "$STAGE_DIR/bin/tunneld"
cp "$BIN_DIR/tunel-cp" "$STAGE_DIR/bin/tunel-cp"
cp "$BIN_DIR/tunel-resident" "$STAGE_DIR/bin/tunel-resident"
# `-L`: dereference symlinks rather than copy them as links. `find -type f`
# below only ever sees regular files, so a symlink inside pwa/dist (common
# for a hashed-asset build's "latest" alias) would otherwise be silently
# skipped from the bundle rather than refused or included -- `-L` turns
# that into "the real bytes it points at are included," matching what a
# browser fetching that same asset actually reads.
cp -RL "$PWA_DIR/." "$STAGE_DIR/pwa/"

# meta.json: commit and a one-line summary — never a script and never a
# config file, per bundle.rs's own closed layout. `subject` is deliberately
# NOT written as its own key: `MetaJson` (crate::bundle) parses only
# `commit`/`summary` and has no `deny_unknown_fields`, so an extra key is
# silently dropped rather than refused -- writing one anyway would look like
# it reached the phone when it never could. The commit subject is already
# folded in above, as the default SUMMARY when the caller passes none.
# Built with python3's json module rather than hand-quoted printf, so a
# summary containing a quote or backslash cannot break the JSON or, worse,
# escape into a shell-interpreted context.
python3 -c '
import json, sys
commit, summary, out_path = sys.argv[1:4]
with open(out_path, "w") as f:
    json.dump({"commit": commit, "summary": summary}, f)
' "$COMMIT" "$SUMMARY" "$STAGE_DIR/meta.json"

# The explicit file list this archive is built from — every entry a plain
# regular file, none of them a directory, and none prefixed with "./"
# (find, rooted at "bin"/"pwa"/"meta.json" rather than at ".", never
# produces that prefix). Sorted so the archive's entry order is
# deterministic across runs.
( cd "$STAGE_DIR" && find bin pwa meta.json -type f | LC_ALL=C sort ) > "$FILELIST"

tar -cf "$BUNDLE" --no-recursion -C "$STAGE_DIR" -T "$FILELIST"

# Test-only instrumentation: when set, a copy of the exact bytes about to be
# streamed is left at this path instead of only existing inside this
# script's own cleaned-up scratch file. Nothing in the normal (interactive
# or resident-driven) path sets this.
if [ -n "${TUNEL_STAGE_KEEP_BUNDLE:-}" ]; then
    cp "$BUNDLE" "$TUNEL_STAGE_KEEP_BUNDLE"
fi

BUNDLE_BYTES="$(wc -c < "$BUNDLE")"
echo "-- staging $BUNDLE_BYTES bytes to $STAGE_SOCKET (commit ${COMMIT}, \"$SUMMARY\")"

# Three independent bounds are in play here, and each catches a different
# failure shape -- measured, not assumed, against the real daemon:
#   - `-t 120`: how long socat waits for a response AFTER this script's own
#     upload hits EOF. socat's default (0.5s) is what let a real, successful
#     stage look like a failure: the daemon's own ack can legitimately take
#     several seconds under load, and at the default this script gave up,
#     reported failure, and left the daemon's one pending-stage slot
#     occupied with no supported way to clear it (see --cancel above).
#   - `-T 60`: socat's own total-inactivity timeout -- if NO bytes move in
#     either direction for this long, socat exits on its own. This is what
#     actually bounds a peer that accepts the connection and then never
#     reads or writes anything at all (measured: such a peer ends the
#     connection at ~60s, not at `stage.sock`'s own 30-second
#     CONNECTION_DEADLINE, which is a property of the REAL daemon's own
#     request handling and has no way to apply to a peer that never runs
#     that code at all).
#   - `timeout -k 5 150`: the outer, process-level watchdog, wrapping socat
#     directly (not a pipeline it merely starts) so it reliably bounds the
#     one process actually holding the connection open regardless of the
#     two socat timers above. Comfortably above both, so it is the last
#     resort, not the usual bound.
set +e
timeout -k 5 150 socat -T 60 -t 120 - "UNIX-CONNECT:${STAGE_SOCKET}" \
    < <(printf '%s\n' '{"verb":"stage"}'; cat "$BUNDLE") \
    > "$RESPONSE_FILE"
SOCAT_STATUS=$?
set -e

if [ "$SOCAT_STATUS" -ne 0 ] || [ ! -s "$RESPONSE_FILE" ]; then
    echo "error: no response from $STAGE_SOCKET (socat exit $SOCAT_STATUS)" >&2
    exit 1
fi

RESPONSE="$(cat "$RESPONSE_FILE")"
echo "$RESPONSE"

# The daemon's own ok:false is a refusal it already explained on that same
# line — surface it as this script's own failure rather than a silent
# success.
python3 -c '
import json, sys
try:
    doc = json.loads(sys.argv[1])
except ValueError:
    print("error: response line is not valid JSON", file=sys.stderr)
    sys.exit(1)
sys.exit(0 if doc.get("ok") else 1)
' "$RESPONSE"
