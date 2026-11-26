#!/usr/bin/env bash
# Build the closed, uncompressed phone-deploy bundle used by staging and releases.
# Usage: BIN_DIR=... PWA_DIR=... COMMIT=... SUMMARY=... SCRATCH_DIR=... \
#     scripts/build-bundle.sh OUT_TAR

set -euo pipefail

if [ "$#" -ne 1 ] || [ -z "$1" ]; then
    echo "error: OUT_TAR is required" >&2
    exit 1
fi
OUT_TAR="$1"
: "${BIN_DIR:?BIN_DIR is required}"
: "${PWA_DIR:?PWA_DIR is required}"
: "${COMMIT?COMMIT is required}"
: "${SUMMARY?SUMMARY is required}"
: "${SCRATCH_DIR:?SCRATCH_DIR is required}"

for b in tunneld tunel-cp tunel-resident; do
    if [ ! -x "$BIN_DIR/$b" ]; then
        echo "error: $BIN_DIR/$b not found or not executable" >&2
        exit 1
    fi
done
if [ ! -d "$PWA_DIR" ]; then
    echo "error: PWA_DIR ($PWA_DIR) not found" >&2
    exit 1
fi
if [ -z "$(find "$PWA_DIR" -type f -print -quit)" ]; then
    echo "error: PWA_DIR ($PWA_DIR) contains no files" >&2
    exit 1
fi
if [ ! -d "$SCRATCH_DIR" ]; then
    echo "error: SCRATCH_DIR ($SCRATCH_DIR) not found" >&2
    exit 1
fi

# Cleanup must stay within the two paths this script allocates with `mktemp`.
STAGE_DIR=""
FILELIST=""
cleanup() {
    if [ -n "$STAGE_DIR" ]; then
        find "$STAGE_DIR" -depth -delete
    fi
    if [ -n "$FILELIST" ]; then
        find "$FILELIST" -delete
    fi
}
trap cleanup EXIT
STAGE_DIR="$(mktemp -d -p "$SCRATCH_DIR")"
FILELIST="$(mktemp -p "$SCRATCH_DIR")"

mkdir -p "$STAGE_DIR/bin" "$STAGE_DIR/pwa"
cp "$BIN_DIR/tunneld" "$STAGE_DIR/bin/tunneld"
cp "$BIN_DIR/tunel-cp" "$STAGE_DIR/bin/tunel-cp"
cp "$BIN_DIR/tunel-resident" "$STAGE_DIR/bin/tunel-resident"
# Dereference asset symlinks so the bundle includes the bytes a browser would
# fetch. Otherwise `find -type f` would silently omit links such as a hashed
# asset's `latest` alias instead of including or refusing them.
cp -RL "$PWA_DIR/." "$STAGE_DIR/pwa/"

# The bundle layout permits metadata, binaries and assets, never scripts or
# config files. The `MetaJson` parser reads only `commit` and `summary` and
# silently ignores unknown keys, so a separate `subject` would never reach the
# phone. The caller includes the commit subject in its default `SUMMARY`.
# Use Python's JSON encoder and argv to prevent quotes or backslashes in the
# summary from breaking the JSON or being interpreted by the shell.
python3 -c '
import json, sys
commit, summary, out_path = sys.argv[1:4]
with open(out_path, "w") as f:
    json.dump({"commit": commit, "summary": summary}, f)
' "$COMMIT" "$SUMMARY" "$STAGE_DIR/meta.json"

# The bundle reader requires regular-file entries without directory entries or
# a `./` prefix. Search from the allowed names rather than `.` and sort the
# list to make archive entry ordering deterministic.
( cd "$STAGE_DIR" && find bin pwa meta.json -type f | LC_ALL=C sort ) > "$FILELIST"

tar -cf "$OUT_TAR" --no-recursion -C "$STAGE_DIR" -T "$FILELIST"
