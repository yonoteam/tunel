#!/usr/bin/env bash
# Sign completed release checksums and verify with the supplied public key.
# Usage: scripts/sign-release.sh OUTDIR SECRET_KEY_FILE PUBLIC_KEY_FILE
set -euo pipefail

fail() { printf 'error: %s\n' "$1" >&2; exit 1; }
[[ $# == 3 ]] || fail 'OUTDIR, SECRET_KEY_FILE and PUBLIC_KEY_FILE are required'
SUMS=$1/SHA256SUMS
SECRET_KEY_FILE=$2
PUBLIC_KEY_FILE=$3
[[ -f $SUMS ]] || fail "$SUMS is missing"
[[ ! -e $SUMS.minisig && ! -L $SUMS.minisig ]] || fail "$SUMS.minisig already exists"
minisign -S -s "$SECRET_KEY_FILE" -m "$SUMS"
if ! minisign -V -p "$PUBLIC_KEY_FILE" -m "$SUMS"; then
    find "$SUMS.minisig" -maxdepth 0 -delete
    fail "signature verification failed with public key $PUBLIC_KEY_FILE"
fi
