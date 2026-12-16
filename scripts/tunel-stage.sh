#!/usr/bin/env bash
# Build the fixed bundle described in crates/tunel-updated/src/bundle.rs
# and stream it to stage.sock. Residents and terminal operators use this
# socket to request phone-approved deploys.
# The module documents the required request wire layout and archive paths.
# Keep the archive consistent with its allowlist.
#
# Usage:
#   scripts/tunel-stage.sh ["one-line summary"]
#   STAGE_SOCKET=/path/to/stage.sock REPO_ROOT=/path/to/tunel \
#       scripts/tunel-stage.sh "fix the thing"
#   scripts/tunel-stage.sh --cancel <request_id>
#
# Read target/release/{tunneld,tunel-cp,tunel-resident} and pwa/dist from
# REPO_ROOT, defaulting to this repository. The bundle parser requires an
# uncompressed tar containing only regular files at allowed paths. Send it
# to STAGE_SOCKET, defaulting to the updater's /run/tunel-updated/stage.sock.
# Print the daemon's JSON reply and fail if it refuses or does not answer.
#
# Use --cancel with the stage acknowledgment's request_id to clear a stage
# when the daemon accepted it but this script missed the reply. Cancellation
# frees the single pending-stage slot without restarting the daemon or
# waiting for its 15-minute expiry.
#
# Passing `.` to tar creates `./`-prefixed names that the bundle parser rejects.
# The builder uses an explicit file list relative to its staging tree, with
# names such as "bin/tunneld" and "pwa/app.js". Directory entries fail with
# `BundleError::NotRegularFile`, so list regular files only.

set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="${REPO_ROOT:-$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)}"
STAGE_SOCKET="${STAGE_SOCKET:-/run/tunel-updated/stage.sock}"

# Defer transport prerequisites until after local validation so help and
# invalid requests produce their intended diagnostics without those tools.
prepare_transport() {
    # The socket uses a raw AF_UNIX stream, so curl cannot replace socat.
    # Python writes JSON headers and validates acknowledgments.
    for _dep in socat python3; do
        if ! command -v "$_dep" >/dev/null 2>&1; then
            echo "error: $_dep is required to speak to stage.sock" >&2
            exit 1
        fi
    done
    # Keep scratch in the project for bundles up to the daemon's 512 MiB cap.
    # Create it only after validating the request and tools.
    SCRATCH_ROOT="$REPO_ROOT/tmp"
    mkdir -p "$SCRATCH_ROOT"
}

# Reject unknown options before treating the first argument as a card summary.
# On 11 November 2026, `--help` was staged twice as a card titled "--help".
# Summaries therefore cannot begin with "-".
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

if [ "${1:-}" = "--cancel" ]; then
    REQUEST_ID="${2:-}"
    if [ -z "$REQUEST_ID" ]; then
        echo "error: --cancel requires the request_id a \`stage\` ack printed" >&2
        exit 1
    fi
    prepare_transport
    RESPONSE_FILE="$(mktemp -p "$SCRATCH_ROOT")"
    trap 'rm -f "$RESPONSE_FILE"' EXIT

    CANCEL_HEADER="$(python3 -c '
import json, sys
print(json.dumps({"verb": "cancel", "request_id": sys.argv[1]}))
' "$REQUEST_ID")"

    set +e
    # Cancellation sends a header followed by EOF, with no body. Use the
    # stage upload's response and inactivity bounds, documented at its call.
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
    # Not exec: the EXIT trap must still remove the response file. Exit with
    # the check's status so a cancel never goes on to stage.
    set +e
    python3 -c '
import json, sys
try:
    doc = json.loads(sys.argv[1])
except ValueError:
    print("error: response line is not valid JSON", file=sys.stderr)
    sys.exit(1)
sys.exit(0 if doc.get("ok") else 1)
' "$RESPONSE"
    CANCEL_STATUS=$?
    set -e
    exit "$CANCEL_STATUS"
fi

SUMMARY="${1:-}"

BIN_DIR="$REPO_ROOT/target/release"
PWA_DIR="$REPO_ROOT/pwa/dist"

for b in tunneld tunel-cp tunel-resident; do
    if [ ! -x "$BIN_DIR/$b" ]; then
        echo "error: $BIN_DIR/$b not found or not executable" >&2
        echo "       run: cargo build --release -p tunneld -p tunel-cp -p tunel-sandbox" >&2
        exit 1
    fi
done
# The staged control plane requires the desk-installed tunel-sandbox, which
# a phone bundle cannot replace. Refuse interface mismatches before sending
# anything because the new control plane would reject every launch.
# The TUNEL_TEST_ONLY_SANDBOX_BIN override is for script tests only.
SANDBOX_BIN="${TUNEL_TEST_ONLY_SANDBOX_BIN:-/usr/local/bin/tunel-sandbox}"
WANT_INTERFACE="$("$BIN_DIR/tunel-cp" sandbox-interface 2>/dev/null)" || {
    echo "error: $BIN_DIR/tunel-cp does not answer sandbox-interface; rebuild it:" >&2
    echo "       cargo build --release -p tunneld -p tunel-cp -p tunel-sandbox" >&2
    exit 1
}
HAVE_INTERFACE="$("$SANDBOX_BIN" --interface-version 2>/dev/null)" || HAVE_INTERFACE="missing or not runnable"
if [ "$HAVE_INTERFACE" != "$WANT_INTERFACE" ]; then
    echo "error: the sandbox installed on this server ($SANDBOX_BIN: $HAVE_INTERFACE) does not match the one this build expects (interface $WANT_INTERFACE)." >&2
    echo "       Residents would refuse to start after the deploy. Install it at the desk first:" >&2
    echo "         cargo build --release -p tunneld -p tunel-cp -p tunel-sandbox && sudo scripts/update-deploy.sh" >&2
    exit 1
fi
if [ ! -d "$PWA_DIR" ]; then
    echo "error: $PWA_DIR not found" >&2
    echo "       run: (cd pwa && npm ci && npm run build)" >&2
    exit 1
fi
# An empty PWA directory would stage only the binaries without reporting
# missing app assets. Refuse it before requesting approval. Stop find at the
# first regular file to avoid traversing the entire tree for an existence check.
if [ -z "$(find "$PWA_DIR" -type f -print -quit)" ]; then
    echo "error: $PWA_DIR contains no files" >&2
    echo "       run: (cd pwa && npm ci && npm run build)" >&2
    exit 1
fi

if ! "$BIN_DIR/tunel-cp" check-private-tmp; then
    echo "error: private temporary backing is not protected; run the desk installer before staging." >&2
    echo "         cargo build --release -p tunneld -p tunel-cp -p tunel-sandbox && sudo scripts/update-deploy.sh" >&2
    exit 1
fi

prepare_transport

# Use `git describe` to mark uncommitted changes in the card's `claimed_commit`.
# A bare `rev-parse HEAD` omits that warning. Neither command verifies which
# source produced target/release, so the card identifies a claimed build.
COMMIT="$(git -C "$REPO_ROOT" describe --always --dirty 2>/dev/null || echo unknown)"
SUBJECT="$(git -C "$REPO_ROOT" log -1 --format=%s 2>/dev/null || echo unknown)"
[ -n "$SUMMARY" ] || SUMMARY="$SUBJECT"

# This caller cleans up the archive and response. The builder separately
# cleans up its staging tree and file list before returning.
BUNDLE="$(mktemp -p "$SCRATCH_ROOT")"
RESPONSE_FILE="$(mktemp -p "$SCRATCH_ROOT")"
cleanup() {
    rm -f "$BUNDLE" "$RESPONSE_FILE"
}
trap cleanup EXIT

BIN_DIR="$BIN_DIR" PWA_DIR="$PWA_DIR" COMMIT="$COMMIT" SUMMARY="$SUMMARY" \
    SCRATCH_DIR="$SCRATCH_ROOT" "$HERE/build-bundle.sh" "$BUNDLE"

# Tests retain the transmitted bytes outside the cleaned-up scratch file.
# Interactive and resident callers do not set this override.
if [ -n "${TUNEL_STAGE_KEEP_BUNDLE:-}" ]; then
    cp "$BUNDLE" "$TUNEL_STAGE_KEEP_BUNDLE"
fi

BUNDLE_BYTES="$(wc -c < "$BUNDLE")"
echo "-- staging $BUNDLE_BYTES bytes to $STAGE_SOCKET (commit ${COMMIT}, \"$SUMMARY\")"

# Measured failure cases require three independent bounds:
#   - The `-t 120` option allows a response after upload EOF. Socat's 0.5s
#     default timed out a successful stage whose acknowledgment took several
#     seconds under load, leaving the pending-stage slot occupied. Use
#     --cancel to recover when the client misses an accepted stage's reply.
#   - The `-T 60` option exits after no bytes move in either direction for
#     60 seconds. A peer accepting without reading or writing was measured
#     to disconnect at about 60s. The real daemon's 30-second
#     `CONNECTION_DEADLINE` cannot bound a peer that does not run daemon code.
#   - The outer timeout sends TERM at 150 seconds and KILL five seconds
#     later. Wrap socat directly so it bounds the process holding the socket,
#     regardless of either socat timer. Its limit exceeds both socat bounds.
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

python3 -c '
import json, sys
try:
    doc = json.loads(sys.argv[1])
except ValueError:
    print("error: response line is not valid JSON", file=sys.stderr)
    sys.exit(1)
sys.exit(0 if doc.get("ok") else 1)
' "$RESPONSE"
